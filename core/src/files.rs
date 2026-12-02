//! Choosing, naming and downloading a job's output files.
//!
//! Shared by `fxr jobs files`, `fxr jobs wait --download` and `fxr batch`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::models::JobFile;
use crate::Client;

/// Downloads attempted at once unless the caller asks for another number.
pub const DEFAULT_PARALLEL: usize = 4;

/// Attempts per file (the first try plus retries).
const ATTEMPTS: u32 = 4;

/// Pick which job files to list/download.
///
/// `original` prefers `kind=exr`. If this job has none (it was rendered as
/// PNG/JPEG/TIFF/WebP, which the farm stores as `converted`), it falls back to
/// the converted stills rather than returning nothing. Source .blend, logs,
/// crash dumps and zip archives are never included unless `all`.
pub fn select_files<'a>(files: &'a [JobFile], kind: &str) -> Result<Vec<&'a JobFile>> {
    let kind = kind.trim().to_ascii_lowercase();
    let of = |k: &str| -> Vec<&'a JobFile> {
        files.iter().filter(|f| f.kind.eq_ignore_ascii_case(k)).collect()
    };
    match kind.as_str() {
        "all" => Ok(files.iter().collect()),
        "converted" => Ok(of("converted")),
        "movie" => Ok(of("movie")),
        "original" | "exr" => {
            let exr = of("exr");
            Ok(if exr.is_empty() { of("converted") } else { exr })
        }
        other => Err(Error::Other(format!(
            "unknown --kind {other} (original, exr, converted, movie, all)"
        ))),
    }
}

/// Name the file type of a selection from its extensions, e.g. "JPEG".
/// Mixed selections (for example `--kind all`) read "mixed".
pub fn output_format_label(files: &[&JobFile]) -> String {
    let mut labels: Vec<&'static str> = Vec::new();
    for f in files {
        let ext = f.filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let label = match ext.as_str() {
            "jpg" | "jpeg" => "JPEG",
            "png" => "PNG",
            "tif" | "tiff" => "TIFF",
            "webp" => "WebP",
            "exr" => "EXR",
            "mp4" => "MP4",
            "webm" => "WebM",
            "mov" => "MOV",
            _ => "output",
        };
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    match labels.as_slice() {
        [one] => (*one).to_string(),
        _ => "mixed".to_string(),
    }
}

// ---- naming -----------------------------------------------------------------

/// The frame number of an output file: the one the API reports, else the last
/// run of digits in its name (`frame_0042.exr` -> 42).
pub fn frame_of(file: &JobFile) -> Option<i64> {
    if let Some(f) = file.frame {
        return Some(f);
    }
    let stem = file.filename.rsplit_once('.').map_or(file.filename.as_str(), |(s, _)| s);
    let mut digits = String::new();
    for c in stem.chars().rev() {
        if c.is_ascii_digit() {
            digits.insert(0, c);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse().ok()
}

fn split_name(filename: &str) -> (&str, &str) {
    filename.rsplit_once('.').unwrap_or((filename, ""))
}

/// Fill a `--name-template` for one file.
///
/// Placeholders: `{frame}` / `{frame:04}` (frame number, zero padded to the
/// width after the colon), `{index}` / `{index:03}` (position in the sorted
/// list, from 1), `{name}` (the caller's name: the source file's name, or the
/// batch job name), `{stem}` (server file name without extension), `{ext}`
/// (extension without the dot) and `{filename}` (the server's file name).
pub fn render_name(template: &str, file: &JobFile, index: usize, name: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or_else(|| Error::Other(format!("name template `{template}`: unclosed `{{`")))?;
        let spec = &after[..close];
        rest = &after[close + 1..];
        let (key, width) = match spec.split_once(':') {
            Some((k, w)) => {
                let width: usize = w.parse().map_err(|_| {
                    Error::Other(format!("name template `{template}`: bad width in `{{{spec}}}`"))
                })?;
                (k, Some(width))
            }
            None => (spec, None),
        };
        let pad = |n: i64| match width {
            Some(w) => format!("{n:0w$}"),
            None => n.to_string(),
        };
        let (stem, ext) = split_name(&file.filename);
        match key {
            "frame" => {
                let n = frame_of(file).ok_or_else(|| {
                    Error::Other(format!(
                        "name template uses {{frame}} but `{}` has no frame number",
                        file.filename
                    ))
                })?;
                out.push_str(&pad(n));
            }
            "index" => out.push_str(&pad(index as i64)),
            "name" => out.push_str(name),
            "stem" => out.push_str(stem),
            "ext" => out.push_str(ext),
            "filename" => out.push_str(&file.filename),
            other => {
                return Err(Error::Other(format!(
                    "name template `{template}`: unknown placeholder `{{{other}}}` \
                     (use frame, index, name, stem, ext, filename)"
                )))
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// A file name with no directory part. The server's name is reduced to its
/// last path component, and a template result may not contain path separators.
fn check_safe(name: &str) -> Result<()> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0');
    if bad {
        return Err(Error::Other(format!("refusing unsafe output file name `{name}`")));
    }
    Ok(())
}

/// Decide the local file name of every file. With no template this is the
/// server's name; with one it is the template filled in per file (files are
/// numbered `{index}` in the order given). Names must be unique, so two frames
/// can't silently overwrite each other.
pub fn plan_names(files: &[&JobFile], template: Option<&str>, name: &str) -> Result<Vec<String>> {
    let mut names = Vec::with_capacity(files.len());
    for (i, f) in files.iter().enumerate() {
        let n = match template {
            Some(t) => render_name(t, f, i + 1, name)?,
            None => f.filename.rsplit(['/', '\\']).next().unwrap_or(&f.filename).to_string(),
        };
        check_safe(&n)?;
        names.push(n);
    }
    let mut seen = std::collections::HashSet::new();
    for n in &names {
        if !seen.insert(n.as_str()) {
            return Err(Error::Other(format!(
                "two output files would both be named `{n}` — add {{frame}} or {{index}} to --name-template"
            )));
        }
    }
    Ok(names)
}

// ---- downloading ------------------------------------------------------------

/// One file that is now on disk.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Downloaded {
    /// The server's name for it.
    pub filename: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// True when a complete copy was already there and nothing was fetched.
    pub skipped: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DownloadReport {
    pub downloaded: Vec<Downloaded>,
    /// `(server file name, error)` for every file that failed all attempts.
    pub failed: Vec<(String, String)>,
}

/// Is `path` already a complete copy? Only true when the size is known and equal.
fn already_complete(path: &Path, size: Option<i64>) -> bool {
    match (std::fs::metadata(path), size) {
        (Ok(m), Some(want)) if want > 0 => m.is_file() && m.len() == want as u64,
        _ => false,
    }
}

async fn fresh_url(client: &Client, job_id: Uuid, file: &JobFile) -> Option<String> {
    let files = client.job_files(job_id).await.ok()?;
    files
        .into_iter()
        .find(|f| match (f.id, file.id) {
            (Some(a), Some(b)) => a == b,
            _ => f.filename == file.filename,
        })
        .and_then(|f| f.download_url)
}

/// Download `files` into `dir` under the matching `names`.
///
/// Up to `parallel` run at once. Files that are already complete (same size)
/// are skipped. Each file is retried with backoff, and the signed URL is
/// refreshed from the API on a retry since those URLs are short-lived.
/// `on_file` is called as each file finishes. One file failing doesn't stop
/// the others: check [`DownloadReport::failed`].
pub async fn download_files(
    client: &Client,
    job_id: Uuid,
    files: &[&JobFile],
    names: &[String],
    dir: &Path,
    parallel: usize,
    on_file: &(dyn Fn(&Downloaded) + Sync),
) -> Result<DownloadReport> {
    assert_eq!(files.len(), names.len());
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| Error::Other(format!("creating {}: {e}", dir.display())))?;

    let results: Vec<std::result::Result<Downloaded, (String, String)>> =
        futures_util::stream::iter(files.iter().zip(names).map(|(file, name)| {
            let dest = dir.join(name);
            async move {
                if already_complete(&dest, file.size_bytes) {
                    let d = Downloaded {
                        filename: file.filename.clone(),
                        bytes: file.size_bytes.unwrap_or(0) as u64,
                        path: dest,
                        skipped: true,
                    };
                    on_file(&d);
                    return Ok(d);
                }
                let mut url = file.download_url.clone();
                let mut last_err = String::from("no download URL");
                for attempt in 0..ATTEMPTS {
                    if attempt > 0 {
                        tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))).await;
                        if let Some(u) = fresh_url(client, job_id, file).await {
                            url = Some(u);
                        }
                    }
                    let Some(u) = url.as_deref() else { continue };
                    match client
                        .download_to_file(u, &dest, file.size_bytes.map(|s| s as u64))
                        .await
                    {
                        Ok(bytes) => {
                            let d = Downloaded {
                                filename: file.filename.clone(),
                                path: dest,
                                bytes,
                                skipped: false,
                            };
                            on_file(&d);
                            return Ok(d);
                        }
                        Err(e) => last_err = e.to_string(),
                    }
                }
                Err((file.filename.clone(), last_err))
            }
        }))
        .buffer_unordered(parallel.max(1))
        .collect()
        .await;

    let mut report = DownloadReport::default();
    for r in results {
        match r {
            Ok(d) => report.downloaded.push(d),
            Err(e) => report.failed.push(e),
        }
    }
    report.downloaded.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(filename: &str, frame: Option<i64>, kind: &str) -> JobFile {
        JobFile {
            id: None,
            kind: kind.into(),
            key: String::new(),
            filename: filename.into(),
            content_type: None,
            size_bytes: Some(10),
            frame,
            created_at: None,
            download_url: None,
        }
    }

    #[test]
    fn frame_number_comes_from_the_api_then_the_name() {
        assert_eq!(frame_of(&file("x.exr", Some(7), "exr")), Some(7));
        assert_eq!(frame_of(&file("frame_0042.exr", None, "exr")), Some(42));
        assert_eq!(frame_of(&file("shot5_0003_final.exr", None, "exr")), Some(3));
        assert_eq!(frame_of(&file("movie.mp4", None, "movie")), None);
    }

    #[test]
    fn templates() {
        let f = file("frame_0042.exr", Some(42), "exr");
        assert_eq!(render_name("{name}_{frame:04}.{ext}", &f, 1, "s5").unwrap(), "s5_0042.exr");
        assert_eq!(render_name("{frame}", &f, 1, "s5").unwrap(), "42");
        assert_eq!(render_name("{index:03}-{stem}.{ext}", &f, 9, "s5").unwrap(), "009-frame_0042.exr");
        assert_eq!(render_name("{filename}", &f, 1, "s5").unwrap(), "frame_0042.exr");
        assert_eq!(render_name("plain.txt", &f, 1, "s5").unwrap(), "plain.txt");
        assert!(render_name("{bogus}", &f, 1, "s5").is_err());
        assert!(render_name("{frame", &f, 1, "s5").is_err());
        assert!(render_name("{frame:x}", &f, 1, "s5").is_err());
        let movie = file("movie.mp4", None, "movie");
        assert!(render_name("{frame}.{ext}", &movie, 1, "s5").is_err());
    }

    #[test]
    fn names_must_be_safe_and_unique() {
        let a = file("a_0001.exr", Some(1), "exr");
        let b = file("a_0002.exr", Some(2), "exr");
        let files = [&a, &b];
        assert_eq!(
            plan_names(&files, Some("s5_{frame:04}.exr"), "s5").unwrap(),
            vec!["s5_0001.exr", "s5_0002.exr"]
        );
        // two files, one name
        assert!(plan_names(&files, Some("same.exr"), "s5").is_err());
        // a template can't escape the output folder
        assert!(plan_names(&files, Some("../{frame}.exr"), "s5").is_err());
        assert!(plan_names(&files, Some("{name}"), "a/b").is_err());
        // no template: the server's name, reduced to its last component
        let nested = file("out/dir/f_0001.exr", Some(1), "exr");
        assert_eq!(plan_names(&[&nested], None, "x").unwrap(), vec!["f_0001.exr"]);
    }

    #[test]
    fn selection_prefers_exr_and_falls_back_to_converted() {
        let files = vec![
            file("a.exr", Some(1), "exr"),
            file("a.png", Some(1), "converted"),
            file("m.mp4", None, "movie"),
            file("src.blend", None, "source"),
        ];
        let names = |k: &str| -> Vec<String> {
            select_files(&files, k).unwrap().iter().map(|f| f.filename.clone()).collect()
        };
        assert_eq!(names("original"), vec!["a.exr"]);
        assert_eq!(names("converted"), vec!["a.png"]);
        assert_eq!(names("movie"), vec!["m.mp4"]);
        assert_eq!(names("all").len(), 4);
        let png_only = vec![file("a.png", Some(1), "converted")];
        assert_eq!(select_files(&png_only, "original").unwrap().len(), 1);
        assert!(select_files(&files, "nonsense").is_err());
    }

    #[test]
    fn complete_copies_are_recognised_by_size() {
        let dir = std::env::temp_dir().join(format!("fxr-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.exr");
        std::fs::write(&p, b"0123456789").unwrap();
        assert!(already_complete(&p, Some(10)));
        assert!(!already_complete(&p, Some(11)));
        assert!(!already_complete(&p, None));
        assert!(!already_complete(&dir.join("missing"), Some(10)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
