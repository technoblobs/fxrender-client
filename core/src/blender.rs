//! Blender versions the public API accepts: 4.2, 4.5, 5.0, and 5.3.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Turn a user string into an API `blender_version`.
///
/// Accepts `4.2`, `4.5`, `5.0`, `5.3`, and a leading `blender-`.
/// `5.3-alpha` is refused. The farm no longer runs that daily build.
pub fn normalize_blender_version(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    let s = s.strip_prefix("blender-").unwrap_or(&s);
    let s = s.strip_prefix("blender").unwrap_or(s).trim_start_matches(['-', ' ']);
    if s.contains("5.3") && s.contains("alpha") {
        return Err("Blender 5.3 Alpha is no longer available. Use 5.3.".into());
    }
    match s {
        "4.2" | "4.2lts" | "4.2-lts" => Ok("4.2".into()),
        "4.5" | "4.5lts" | "4.5-lts" => Ok("4.5".into()),
        "5.0" | "5" => Ok("5.0".into()),
        "5.3" | "5.3.0" => Ok("5.3".into()),
        "auto" => Ok("auto".into()),
        other => Err(format!(
            "unknown Blender version `{other}` — use 4.2, 4.5, 5.0, 5.3, or auto"
        )),
    }
}

/// A Blender version chosen for the farm, plus whether it is exactly the
/// version the scene was saved in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    /// One of `4.2`, `4.5`, `5.0`, `5.3`.
    pub version: String,
    /// The scene's own version as written in the file (`5.1`), when known.
    pub saved: Option<String>,
    /// False when the farm has no build of `saved`, so `version` is the
    /// nearest newer one (or the newest, when the file is newer than any).
    pub exact: bool,
}

/// Supported farm versions as a 3-digit file code, oldest first.
const SUPPORTED: [(u32, &str); 4] = [(402, "4.2"), (405, "4.5"), (500, "5.0"), (503, "5.3")];

/// Pick the farm version for a scene saved in Blender `code` (`501` is 5.1).
///
/// A newer Blender opens an older file, but not the other way round without
/// losing features, so this takes the smallest supported version that is at
/// least as new as the file. A file newer than every farm version gets the
/// newest one.
pub fn pick_for_code(code: u32) -> Picked {
    let saved = format!("{}.{}", code / 100, code % 100);
    for (c, v) in SUPPORTED {
        if code <= c {
            return Picked { version: v.into(), saved: Some(saved), exact: code == c };
        }
    }
    let (_, newest) = SUPPORTED[SUPPORTED.len() - 1];
    Picked { version: newest.into(), saved: Some(saved), exact: false }
}

/// Pick a farm version from an inspect `blender_saved` string such as
/// `5.1.0` or `4.5.3 LTS`. Unknown values stay on 4.5, which is what the API
/// uses when a client omits the field.
pub fn blender_version_from_saved(saved: Option<&str>) -> String {
    pick_from_saved(saved).version
}

/// Like [`blender_version_from_saved`], but also says whether the farm has
/// the scene's exact version. `None` when the string has no version in it.
pub fn pick_from_saved(saved: Option<&str>) -> Picked {
    let s = saved.unwrap_or("").trim();
    let mut digits = s
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    match (digits.next(), digits.next()) {
        (Some(major), Some(minor)) if major >= 2 => pick_for_code(major * 100 + minor),
        _ => Picked { version: "4.5".into(), saved: None, exact: false },
    }
}

/// Read the version written in a `.blend` header.
pub fn sniff_blend_file(path: &Path) -> Option<String> {
    sniff_blend_file_detail(path).map(|p| p.version)
}

/// Read the version in a `.blend` header and say whether the farm has it.
/// Handles plain files and zstd-compressed ones (what Blender writes with
/// "compress" on). `None` for anything else, such as a `.zip`.
pub fn sniff_blend_file_detail(path: &Path) -> Option<Picked> {
    let header = read_header(path)?;
    code_from_header(&header).map(pick_for_code)
}

/// The first bytes of the `.blend`, decompressed if it is zstd-compressed.
fn read_header(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut buf = Vec::with_capacity(HEADER_LEN);
    if magic == ZSTD_MAGIC {
        // Only the first block is decoded, so a multi-hundred-MB scene costs almost nothing.
        let mut dec = ruzstd::decoding::StreamingDecoder::new(std::io::BufReader::new(file)).ok()?;
        (&mut dec).take(HEADER_LEN as u64).read_to_end(&mut buf).ok()?;
    } else {
        file.take(HEADER_LEN as u64).read_to_end(&mut buf).ok()?;
    }
    Some(buf)
}

/// Longest header Blender writes (`BLENDER17-01v0503`).
const HEADER_LEN: usize = 17;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// The farm version for a header, or `None` if it isn't a plain `.blend`.
pub fn version_from_header(buf: &[u8]) -> Option<&'static str> {
    let picked = code_from_header(buf).map(pick_for_code)?;
    SUPPORTED.iter().map(|(_, v)| *v).find(|v| *v == picked.version)
}

/// The version code in a header (`503` for Blender 5.3), or `None`.
///
/// Two layouts exist:
/// - Blender 4.x and older: `BLENDER-v405` (pointer size, endianness, then 3 digits).
/// - Blender 5.0 and newer: `BLENDER17-01v0503` (header length, `-`, file-format
///   version, `v`, then 4 digits: major and minor, two digits each).
pub fn code_from_header(buf: &[u8]) -> Option<u32> {
    if buf.len() < 12 || &buf[..7] != b"BLENDER" {
        return None;
    }
    let digits = |b: &[u8]| -> Option<u32> {
        if b.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(b).ok()?.parse().ok()
        } else {
            None
        }
    };
    // 4.x: "BLENDER" + ('_'|'-') + ('v'|'V') + 3 digits
    if matches!(buf[7], b'-' | b'_') && matches!(buf[8], b'v' | b'V') {
        return digits(&buf[9..12]);
    }
    // 5.x: "BLENDER" + 2 digits + '-' + 2 digits + 'v' + 4 digits
    if buf.len() >= 17
        && buf[7].is_ascii_digit()
        && buf[8].is_ascii_digit()
        && matches!(buf[9], b'-' | b'_')
        && buf[10].is_ascii_digit()
        && buf[11].is_ascii_digit()
        && matches!(buf[12], b'v' | b'V')
    {
        let major = digits(&buf[13..15])?;
        let minor = digits(&buf[15..17])?;
        return Some(major * 100 + minor);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases() {
        assert_eq!(normalize_blender_version("5.3").unwrap(), "5.3");
        assert_eq!(normalize_blender_version("5.3.0").unwrap(), "5.3");
        assert!(normalize_blender_version("blender-5.3-alpha").is_err());
        assert_eq!(normalize_blender_version("4.5").unwrap(), "4.5");
        assert_eq!(normalize_blender_version("5.0").unwrap(), "5.0");
        assert!(normalize_blender_version("2.93").is_err());
    }

    #[test]
    fn classic_and_v5_headers() {
        // Blender 4.x
        assert_eq!(version_from_header(b"BLENDER-v405...."), Some("4.5"));
        assert_eq!(version_from_header(b"BLENDER_v402...."), Some("4.2"));
        // Blender 5.x, as written by the real thing
        assert_eq!(version_from_header(b"BLENDER17-01v0503"), Some("5.3"));
        assert_eq!(version_from_header(b"BLENDER17-01v0500"), Some("5.0"));
    }

    #[test]
    fn saved_string() {
        assert_eq!(blender_version_from_saved(Some("5.3.0 Alpha")), "5.3");
        assert_eq!(blender_version_from_saved(Some("5.3.0")), "5.3");
        assert_eq!(blender_version_from_saved(Some("4.2")), "4.2");
        assert_eq!(blender_version_from_saved(None), "4.5");
        assert_eq!(blender_version_from_saved(Some("garbage")), "4.5");
    }

    #[test]
    fn unsupported_versions_use_the_nearest_newer_build() {
        // 5.1 has no farm build: 5.3 is the next one up, and the caller is told.
        let p = pick_for_code(501);
        assert_eq!((p.version.as_str(), p.exact), ("5.3", false));
        assert_eq!(p.saved.as_deref(), Some("5.1"));
        assert_eq!(pick_for_code(404).version, "4.5");
        assert_eq!(pick_for_code(401).version, "4.2");
        assert!(pick_for_code(503).exact);
        // newer than anything the farm runs
        let p = pick_for_code(600);
        assert_eq!((p.version.as_str(), p.exact), ("5.3", false));
        assert_eq!(pick_from_saved(Some("5.1.0")).version, "5.3");
        assert!(!pick_from_saved(Some("5.1.0")).exact);
    }

    #[test]
    fn header_code() {
        assert_eq!(code_from_header(b"BLENDER17-01v0501"), Some(501));
        assert_eq!(code_from_header(b"BLENDER-v405...."), Some(405));
        assert_eq!(code_from_header(b"not a blend file"), None);
        assert_eq!(code_from_header(b"BLENDER17-01vXXXX"), None);
        // 5.1 has no farm build: the next one up
        assert_eq!(version_from_header(b"BLENDER17-01v0501"), Some("5.3"));
    }

    #[test]
    fn reads_plain_and_zstd_compressed_files() {
        let dir = std::env::temp_dir().join(format!("fxr-blend-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let body = b"BLENDER17-01v0503 and then a lot of scene data".to_vec();

        let plain = dir.join("plain.blend");
        std::fs::write(&plain, &body).unwrap();
        let p = sniff_blend_file_detail(&plain).unwrap();
        assert_eq!((p.version.as_str(), p.exact), ("5.3", true));

        // a zstd frame holding the same bytes (raw block: no compressor needed)
        let mut z = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, body.len() as u8];
        let hdr = ((body.len() as u32) << 3) | 1; // last block, raw
        z.extend_from_slice(&hdr.to_le_bytes()[..3]);
        z.extend_from_slice(&body);
        let packed = dir.join("packed.blend");
        std::fs::write(&packed, &z).unwrap();
        assert_eq!(sniff_blend_file(&packed).as_deref(), Some("5.3"));

        let zip = dir.join("scene.zip");
        std::fs::write(&zip, b"PK\x03\x04 not a blend file").unwrap();
        assert!(sniff_blend_file_detail(&zip).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
