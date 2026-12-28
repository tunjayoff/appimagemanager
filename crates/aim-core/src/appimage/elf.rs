use crate::error::{AimError, Result};
use crate::model::AppImageFormat;
use goblin::elf::{Elf, section_header::SHT_NOBITS};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const APPIMAGE_TYPE1_MAGIC: &[u8; 3] = b"AI\x01";
const APPIMAGE_TYPE2_MAGIC: &[u8; 3] = b"AI\x02";
const SQUASHFS_MAGIC_LE: &[u8; 4] = b"hsqs";
/// On-disk size of a SquashFS v4.0 superblock (Linux `squashfs_super_block`).
const SQUASHFS_SUPERBLOCK_LEN: usize = 96;
/// Valid SquashFS v4 data block size bounds (4 KiB ..= 1 MiB).
const MIN_SQUASHFS_BLOCK_SIZE: u32 = 4 * 1024;
const MAX_SQUASHFS_BLOCK_SIZE: u32 = 1024 * 1024;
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

    // Verify SquashFS superblock at computed ELF end (refining with goblin section/segment bounds),
    // or scan first 4 MiB validating the 96-byte SquashFS v4 superblock on each candidate.
    let computed_elf_end = refine_elf_end(&mut file, file_len, computed_elf_end)?;
    let squashfs_offset = find_squashfs_offset(&mut file, file_len, computed_elf_end)?;
    let Some(offset) = squashfs_offset else {
        return Err(AimError::InvalidAppImage {
            path: path.to_path_buf(),
            reason: "no valid SquashFS payload ('hsqs') found after ELF runtime".into(),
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

/// Computes the true end of the ELF runtime by taking the maximum of the header table end,
/// all file-backed section extents, and all program segment file extents via `goblin`.
fn refine_elf_end(file: &mut File, file_len: u64, header_end: u64) -> Result<u64> {
    let read_len = usize::try_from(file_len.min(MAX_ELF_INSPECT_BYTES as u64)).unwrap_or(0);
    if read_len < 64 {
        return Ok(header_end);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut prefix = vec![0u8; read_len];
    file.read_exact(&mut prefix)?;

    let Ok(elf) = Elf::parse(&prefix) else {
        return Ok(header_end);
    };

    let mut end = header_end;
    for sh in &elf.section_headers {
        if sh.sh_type != SHT_NOBITS {
            end = end.max(sh.sh_offset.saturating_add(sh.sh_size));
        }
    }
    for ph in &elf.program_headers {
        end = end.max(ph.p_offset.saturating_add(ph.p_filesz));
    }
    Ok(end)
}

fn find_squashfs_offset(file: &mut File, file_len: u64, hint: u64) -> Result<Option<u64>> {
    let sb_len = SQUASHFS_SUPERBLOCK_LEN as u64;
    if hint > 0 && hint.checked_add(sb_len).is_some_and(|end| end <= file_len) {
        file.seek(SeekFrom::Start(hint))?;
        let mut sb = [0u8; SQUASHFS_SUPERBLOCK_LEN];
        file.read_exact(&mut sb)?;
        if is_valid_squashfs_v4_superblock(&sb, file_len - hint) {
            return Ok(Some(hint));
        }
    }

    // Fallback: bounded scan within the first 4 MiB, validating the full 96-byte SquashFS v4
    // superblock so literal `"hsqs"` bytes inside the ELF runtime are skipped.
    let scan_len = usize::try_from(file_len.min(MAX_ELF_INSPECT_BYTES as u64)).unwrap_or(0);
    if scan_len < 64 + SQUASHFS_SUPERBLOCK_LEN {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; scan_len];
    file.read_exact(&mut buf)?;

    let last_start = buf.len().saturating_sub(SQUASHFS_SUPERBLOCK_LEN);
    for idx in 64..=last_start {
        if &buf[idx..idx + 4] == SQUASHFS_MAGIC_LE
            && let Ok(sb) =
                <&[u8; SQUASHFS_SUPERBLOCK_LEN]>::try_from(&buf[idx..idx + SQUASHFS_SUPERBLOCK_LEN])
            && is_valid_squashfs_v4_superblock(sb, file_len.saturating_sub(idx as u64))
        {
            return Ok(Some(idx as u64));
        }
    }
    Ok(None)
}

/// Validates key fields of a 96-byte little-endian SquashFS v4.0 superblock.
fn is_valid_squashfs_v4_superblock(
    sb: &[u8; SQUASHFS_SUPERBLOCK_LEN],
    remaining_file_bytes: u64,
) -> bool {
    if &sb[0..4] != SQUASHFS_MAGIC_LE {
        return false;
    }
    let block_size = u32::from_le_bytes([sb[12], sb[13], sb[14], sb[15]]);
    let compression_id = u16::from_le_bytes([sb[20], sb[21]]);
    let block_log = u16::from_le_bytes([sb[22], sb[23]]);
    let s_major = u16::from_le_bytes([sb[28], sb[29]]);
    let s_minor = u16::from_le_bytes([sb[30], sb[31]]);
    let bytes_used = u64::from_le_bytes([
        sb[40], sb[41], sb[42], sb[43], sb[44], sb[45], sb[46], sb[47],
    ]);

    s_major == 4
        && s_minor == 0
        && (1..=6).contains(&compression_id)
        && block_size.is_power_of_two()
        && (MIN_SQUASHFS_BLOCK_SIZE..=MAX_SQUASHFS_BLOCK_SIZE).contains(&block_size)
        && 1u32.checked_shl(u32::from(block_log)) == Some(block_size)
        && bytes_used >= SQUASHFS_SUPERBLOCK_LEN as u64
        && bytes_used <= remaining_file_bytes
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

#[cfg(test)]
mod tests {
    use super::*;
    use backhand::{FilesystemWriter, NodeHeader};
    use std::io::Cursor;

    fn minimal_squashfs() -> Vec<u8> {
        let mut writer = FilesystemWriter::default();
        let header = NodeHeader {
            permissions: 0o755,
            ..NodeHeader::default()
        };
        assert!(
            writer
                .push_file(Cursor::new(b"#!/bin/sh\n".to_vec()), "AppRun", header)
                .is_ok()
        );
        let mut out = Cursor::new(Vec::new());
        assert!(writer.write(&mut out).is_ok());
        out.into_inner()
    }

    #[test]
    fn max_e_shoff_does_not_overflow_and_returns_invalid_appimage() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let mut bad = vec![0u8; 160];
        bad[0..4].copy_from_slice(ELF_MAGIC);
        bad[4..7].copy_from_slice(&[2, 1, 1]);
        bad[8..11].copy_from_slice(APPIMAGE_TYPE2_MAGIC);
        bad[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
        let path = tmp.path().join("overflow.AppImage");
        assert!(std::fs::write(&path, bad).is_ok());
        assert!(matches!(
            inspect_elf_header(&path),
            Err(AimError::InvalidAppImage { .. })
        ));
    }

    #[test]
    fn fallback_scan_skips_false_hsqs_literal_in_elf_padding() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let sq = minimal_squashfs();
        let mut bytes = vec![0u8; 256];
        bytes[0..4].copy_from_slice(ELF_MAGIC);
        bytes[4..7].copy_from_slice(&[2, 1, 1]);
        bytes[8..11].copy_from_slice(APPIMAGE_TYPE2_MAGIC);
        // Stripped section table (`e_shoff = 0`) + false `"hsqs"` literal inside ELF padding.
        bytes[100..104].copy_from_slice(SQUASHFS_MAGIC_LE);
        bytes.extend_from_slice(&sq);

        let path = tmp.path().join("stripped.AppImage");
        assert!(std::fs::write(&path, &bytes).is_ok());
        let info = inspect_elf_header(&path).unwrap_or_else(|e| panic!("inspect: {e}"));
        assert_eq!(info.format, AppImageFormat::Type2ElfSquashFs);
        assert_eq!(info.squashfs_offset, Some(256));
    }

    #[test]
    fn goblin_reads_upd_info_and_real_section_bounds() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let sq = minimal_squashfs();
        let upd_str = b"gh-releases-zsync|owner|repo|latest|Demo-*x86_64.AppImage.zsync\0";
        let shstrtab = b"\0.shstrtab\0.upd_info\0";

        // Layout:
        //   0..64:   ELF64 header
        //   64..256: Section header table (3 * 64 = 192 bytes) — placed BEFORE section data!
        //   256..:   .shstrtab, then .upd_info
        //   end:     SquashFS payload (proves section data past e_shoff is accounted for)
        let shoff: u64 = 64;
        let shstrtab_off: u64 = 256;
        let upd_off: u64 = shstrtab_off + shstrtab.len() as u64;
        let sq_offset: u64 = upd_off + upd_str.len() as u64;

        let mut bytes = vec![0u8; usize::try_from(sq_offset).unwrap_or(0)];
        bytes[0..4].copy_from_slice(ELF_MAGIC);
        bytes[4..7].copy_from_slice(&[2, 1, 1]);
        bytes[8..11].copy_from_slice(APPIMAGE_TYPE2_MAGIC);
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        bytes[40..48].copy_from_slice(&shoff.to_le_bytes());
        bytes[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        bytes[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        bytes[60..62].copy_from_slice(&3u16.to_le_bytes()); // e_shnum
        bytes[62..64].copy_from_slice(&1u16.to_le_bytes()); // e_shstrndx = 1

        // Section 1: .shstrtab (name offset 1, SHT_STRTAB = 3)
        let s1 = 64 + 64;
        bytes[s1..s1 + 4].copy_from_slice(&1u32.to_le_bytes());
        bytes[s1 + 4..s1 + 8].copy_from_slice(&3u32.to_le_bytes());
        bytes[s1 + 24..s1 + 32].copy_from_slice(&shstrtab_off.to_le_bytes());
        bytes[s1 + 32..s1 + 40].copy_from_slice(&(shstrtab.len() as u64).to_le_bytes());

        // Section 2: .upd_info (name offset 11, SHT_PROGBITS = 1)
        let s2 = 64 + 128;
        bytes[s2..s2 + 4].copy_from_slice(&11u32.to_le_bytes());
        bytes[s2 + 4..s2 + 8].copy_from_slice(&1u32.to_le_bytes());
        bytes[s2 + 24..s2 + 32].copy_from_slice(&upd_off.to_le_bytes());
        bytes[s2 + 32..s2 + 40].copy_from_slice(&(upd_str.len() as u64).to_le_bytes());

        let strtab_pos = usize::try_from(shstrtab_off).unwrap_or(0);
        bytes[strtab_pos..strtab_pos + shstrtab.len()].copy_from_slice(shstrtab);
        let upd_pos = usize::try_from(upd_off).unwrap_or(0);
        bytes[upd_pos..upd_pos + upd_str.len()].copy_from_slice(upd_str);
        bytes.extend_from_slice(&sq);

        let path = tmp.path().join("with-upd.AppImage");
        assert!(std::fs::write(&path, &bytes).is_ok());
        let info = inspect_elf_header(&path).unwrap_or_else(|e| panic!("inspect: {e}"));
        assert_eq!(info.squashfs_offset, Some(sq_offset));
        assert_eq!(
            info.update_info.as_deref(),
            Some("gh-releases-zsync|owner|repo|latest|Demo-*x86_64.AppImage.zsync")
        );
    }
}
