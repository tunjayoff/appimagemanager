use crate::error::{AimError, Result};
use crate::model::AppImageFormat;
use goblin::elf::Elf;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const APPIMAGE_TYPE1_MAGIC: &[u8; 3] = b"AI\x01";
const APPIMAGE_TYPE2_MAGIC: &[u8; 3] = b"AI\x02";
const SQUASHFS_MAGIC_LE: &[u8; 4] = b"hsqs";
/// Maximum bytes of the ELF runtime prefix we read into memory when inspecting headers.
const MAX_ELF_INSPECT_BYTES: usize = 4 * 1024 * 1024;

/// Low-level structural information read from an AppImage's ELF runtime prefix.
#[derive(Debug, Clone)]
pub struct ElfAppImageInfo {
    pub format: AppImageFormat,
    pub squashfs_offset: Option<u64>,
    pub update_info: Option<String>,
}

/// Inspects an AppImage file's binary headers without executing it.
pub fn inspect_elf_header(path: &Path) -> Result<ElfAppImageInfo> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 64 {
        return Err(AimError::InvalidAppImage {
            path: path.to_path_buf(),
            reason: "file is too small to be a valid AppImage".into(),
        });
    }

    let mut head = [0u8; 64];
    file.read_exact(&mut head)?;

    if &head[0..4] != ELF_MAGIC {
        return Err(AimError::InvalidAppImage {
            path: path.to_path_buf(),
            reason: "missing ELF magic header".into(),
        });
    }

    // AppImage embeds magic bytes at ELF e_ident[8..11].
    let is_type2_magic = &head[8..11] == APPIMAGE_TYPE2_MAGIC;
    let is_type1_magic = &head[8..11] == APPIMAGE_TYPE1_MAGIC;

    // Parse ELF64/ELF32 header fields directly to find exact runtime size (section table end).
    let elf_class = head[4]; // 1 = 32-bit, 2 = 64-bit
    let elf_data = head[5]; // 1 = little-endian, 2 = big-endian
    if elf_data != 1 {
        return Err(AimError::UnsupportedFormat {
            format: "big-endian ELF".into(),
            details: "only little-endian ELF AppImages are supported".into(),
        });
    }

    let computed_elf_end: u64 = match elf_class {
        2 => {
            let e_shoff = u64::from_le_bytes(head[40..48].try_into().unwrap_or([0; 8]));
            let e_shentsize = u16::from_le_bytes(head[58..60].try_into().unwrap_or([0; 2]));
            let e_shnum = u16::from_le_bytes(head[60..62].try_into().unwrap_or([0; 2]));
            e_shoff.saturating_add(u64::from(e_shentsize).saturating_mul(u64::from(e_shnum)))
        }
        1 => {
            let e_shoff = u64::from(u32::from_le_bytes(
                head[32..36].try_into().unwrap_or([0; 4]),
            ));
            let e_shentsize = u16::from_le_bytes(head[46..48].try_into().unwrap_or([0; 2]));
            let e_shnum = u16::from_le_bytes(head[48..50].try_into().unwrap_or([0; 2]));
            e_shoff.saturating_add(u64::from(e_shentsize).saturating_mul(u64::from(e_shnum)))
        }
        other => {
            return Err(AimError::InvalidAppImage {
                path: path.to_path_buf(),
                reason: format!("unknown ELF class {other}"),
            });
        }
    };

    // Check for Type 1 ISO9660 signature at sector 16 (offset 0x8001).
    if is_type1_magic || (!is_type2_magic && has_iso9660_magic(&mut file, file_len)?) {
        return Ok(ElfAppImageInfo {
            format: AppImageFormat::Type1Iso9660,
            squashfs_offset: None,
            update_info: None,
        });
    }

    // Verify SquashFS magic at computed ELF end, or scan first 4 MiB as a safe fallback
    // for runtimes with stripped section tables.
    let squashfs_offset = find_squashfs_offset(&mut file, file_len, computed_elf_end)?;
    let Some(offset) = squashfs_offset else {
        return Err(AimError::InvalidAppImage {
            path: path.to_path_buf(),
            reason: "no SquashFS payload ('hsqs') found after ELF runtime".into(),
        });
    };

    // Read ELF runtime prefix to extract `.upd_info` section via goblin.
    let update_info = extract_upd_info(&mut file, offset).unwrap_or(None);

    Ok(ElfAppImageInfo {
        format: AppImageFormat::Type2ElfSquashFs,
        squashfs_offset: Some(offset),
        update_info,
    })
}

fn has_iso9660_magic(file: &mut File, file_len: u64) -> Result<bool> {
    const ISO_MAGIC_OFFSET: u64 = 0x8001;
    if file_len < ISO_MAGIC_OFFSET + 5 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(ISO_MAGIC_OFFSET))?;
    let mut buf = [0u8; 5];
    file.read_exact(&mut buf)?;
    Ok(&buf == b"CD001")
}

fn find_squashfs_offset(file: &mut File, file_len: u64, hint: u64) -> Result<Option<u64>> {
    if hint > 0 && hint + 4 <= file_len {
        file.seek(SeekFrom::Start(hint))?;
        let mut magic = [0u8; 4];
        file.read_exact(&mut magic)?;
        if &magic == SQUASHFS_MAGIC_LE {
            return Ok(Some(hint));
        }
    }

    // Fallback: bounded scan within the first 4 MiB for `hsqs` superblock magic.
    let scan_len = usize::try_from(file_len.min(MAX_ELF_INSPECT_BYTES as u64)).unwrap_or(0);
    if scan_len < 68 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; scan_len];
    file.read_exact(&mut buf)?;

    for idx in (64..buf.len().saturating_sub(4)).step_by(1) {
        if &buf[idx..idx + 4] == SQUASHFS_MAGIC_LE {
            return Ok(Some(idx as u64));
        }
    }
    Ok(None)
}

fn extract_upd_info(file: &mut File, runtime_len: u64) -> Result<Option<String>> {
    let read_len = usize::try_from(runtime_len.min(MAX_ELF_INSPECT_BYTES as u64)).unwrap_or(0);
    if read_len < 64 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut elf_bytes = vec![0u8; read_len];
    file.read_exact(&mut elf_bytes)?;

    let Ok(elf) = Elf::parse(&elf_bytes) else {
        return Ok(None);
    };

    for sh in &elf.section_headers {
        let Some(name) = elf.shdr_strtab.get_at(sh.sh_name) else {
            continue;
        };
        if name == ".upd_info" {
            let start = usize::try_from(sh.sh_offset).unwrap_or(usize::MAX);
            let size = usize::try_from(sh.sh_size).unwrap_or(0);
            if let Some(end) = start.checked_add(size)
                && end <= elf_bytes.len()
            {
                let raw = &elf_bytes[start..end];
                let trimmed = raw.split(|&b| b == 0).next().unwrap_or(&[]).trim_ascii();
                if !trimmed.is_empty()
                    && let Ok(s) = std::str::from_utf8(trimmed)
                {
                    return Ok(Some(s.to_owned()));
                }
            }
        }
    }

    Ok(None)
}
