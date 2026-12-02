//! Batch manifests: several render jobs described in one TOML file.
//!
//! ```toml
//! [defaults]
//! blender = "auto"
//! resolution = [1920, 804]
//! name_template = "{name}_{frame:04}.{ext}"
//!
//! [[job]]
//! name = "shot5"
//! source = "build/shot5.blend"
//! frames = "1-104"
//! samples = 28
//! ```
//!
//! This module only parses and checks the file and keeps the state file that
//! remembers which jobs were submitted. It makes no network calls, so a bad
//! manifest is refused before anything is uploaded.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::blender::normalize_blender_version;
use crate::error::{Error, Result};

/// Jobs allowed in one batch unless the caller raises it.
pub const DEFAULT_MAX_JOBS: usize = 50;

/// Pause between job submissions. The API allows 60 writes a minute, and each
/// new upload also spends writes, so this keeps a batch under the limit.
pub const SUBMIT_INTERVAL: Duration = Duration::from_millis(1200);

const FORMATS: [&str; 5] = ["exr", "png", "jpeg", "tiff", "webp"];
const ENGINES: [&str; 2] = ["cycles", "eevee"];

/// Every field a manifest entry may set. `[defaults]` and each `[[job]]` use
/// the same fields; a job's value wins over the default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: Option<String>,
    /// A `.blend`/`.zip` path (relative to the manifest) or an asset id.
    pub source: Option<String>,
    /// `"1-104"` or `"5"`.
    pub frames: Option<String>,
    pub frame_start: Option<i64>,
    pub frame_end: Option<i64>,
    pub frame_step: Option<i64>,
    pub samples: Option<i64>,
    /// `[width, height]`.
    pub resolution: Option<[i64; 2]>,
    pub engine: Option<String>,
    pub blender: Option<String>,
    pub output_format: Option<String>,
    pub fps: Option<i64>,
    pub movie: Option<bool>,
    pub keep: Option<bool>,
    /// Used when downloading: see `fxr jobs wait --name-template`.
    pub name_template: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default)]
    pub defaults: Entry,
    #[serde(default)]
    pub job: Vec<Entry>,
}

/// One job with every default filled in and every path made absolute.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedJob {
    pub name: String,
    /// Absolute path to a file, or an asset id.
    pub source: String,
    pub frame_start: i64,
    pub frame_end: i64,
    pub frame_step: i64,
    pub samples: i64,
    pub resolution_x: i64,
    pub resolution_y: i64,
    pub engine: String,
    /// `auto` or a farm version.
    pub blender: String,
    pub output_format: String,
    pub fps: i64,
    pub movie: bool,
    pub keep: bool,
    pub name_template: Option<String>,
}

impl ResolvedJob {
    /// A hash of everything that changes what the job renders. A batch re-run
    /// uses it to tell "already submitted" from "edited since".
    pub fn fingerprint(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        Sha256::digest(json.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn frame_count(&self) -> i64 {
        (self.frame_end - self.frame_start) / self.frame_step + 1
    }

    /// The source as an asset id, if it is one.
    pub fn asset_id(&self) -> Option<Uuid> {
        Uuid::parse_str(&self.source).ok()
    }
}

/// `"1-104"` -> (1, 104); `"5"` -> (5, 5).
pub fn parse_frames(s: &str) -> Result<(i64, i64)> {
    let bad = || Error::Other(format!("bad frames `{s}` — use `1-104` or `5`"));
    let s = s.trim();
    // a leading minus is a negative frame, so split on a '-' that follows a digit
    let split = s
        .char_indices()
        .skip(1)
        .find(|(i, c)| *c == '-' && s.as_bytes()[i - 1].is_ascii_digit())
        .map(|(i, _)| i);
    match split {
        Some(i) => Ok((
            s[..i].trim().parse().map_err(|_| bad())?,
            s[i + 1..].trim().parse().map_err(|_| bad())?,
        )),
        None => {
            let n = s.parse().map_err(|_| bad())?;
            Ok((n, n))
        }
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && n != "."
        && n != ".."
}

/// Parse and check a manifest. Nothing is read from the network.
///
/// `base` is the folder relative `source` paths are resolved against (the
/// manifest's own folder). Fails when the file isn't valid, a source file is
/// missing, a name repeats, or there are more than `max_jobs` jobs.
pub fn load(path: &Path, max_jobs: usize) -> Result<Vec<ResolvedJob>> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Other(format!("reading {}: {e}", path.display())))?;
    let base = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    resolve(&text, base, max_jobs)
        .map_err(|e| Error::Other(format!("{}: {e}", path.display())))
}

pub fn resolve(text: &str, base: &Path, max_jobs: usize) -> Result<Vec<ResolvedJob>> {
    let m: Manifest = toml::from_str(text).map_err(|e| Error::Other(e.to_string()))?;
    if m.defaults.name.is_some() || m.defaults.source.is_some() {
        return Err(Error::Other("[defaults] can't set `name` or `source`; set them on each [[job]]".into()));
    }
    if m.job.is_empty() {
        return Err(Error::Other("no [[job]] entries".into()));
    }
    if m.job.len() > max_jobs {
        return Err(Error::Other(format!(
            "{} jobs is more than the limit of {max_jobs}. Split the manifest, or raise it with --max-jobs.",
            m.job.len()
        )));
    }

    let d = &m.defaults;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, j) in m.job.iter().enumerate() {
        let label = j.name.clone().unwrap_or_else(|| format!("#{}", i + 1));
        let err = |msg: String| Error::Other(format!("job {label}: {msg}"));
        let pick = |a: &Option<String>, b: &Option<String>| a.clone().or_else(|| b.clone());

        let name = j.name.clone().ok_or_else(|| err("missing `name`".into()))?;
        if !valid_name(&name) {
            return Err(err("`name` may only use letters, digits, `.`, `_` and `-` (max 64)".into()));
        }
        if !seen.insert(name.clone()) {
            return Err(err("`name` is used by another job".into()));
        }
        let raw_source = j.source.clone().ok_or_else(|| err("missing `source`".into()))?;
        let source = if Uuid::parse_str(&raw_source).is_ok() {
            raw_source
        } else {
            let p = PathBuf::from(&raw_source);
            let p = if p.is_absolute() { p } else { base.join(p) };
            if !p.is_file() {
                return Err(err(format!("source file not found: {}", p.display())));
            }
            p.to_string_lossy().into_owned()
        };

        let (frame_start, frame_end) = match pick(&j.frames, &d.frames) {
            Some(f) => parse_frames(&f).map_err(|e| err(e.to_string()))?,
            None => {
                let s = j.frame_start.or(d.frame_start);
                let e = j.frame_end.or(d.frame_end);
                match (s, e) {
                    (Some(s), Some(e)) => (s, e),
                    _ => return Err(err("set `frames` (for example \"1-48\")".into())),
                }
            }
        };
        let frame_step = j.frame_step.or(d.frame_step).unwrap_or(1);
        let samples = j.samples.or(d.samples).unwrap_or(128);
        let [resolution_x, resolution_y] = j.resolution.or(d.resolution).unwrap_or([1920, 1080]);
        let engine = pick(&j.engine, &d.engine).unwrap_or_else(|| "cycles".into()).to_ascii_lowercase();
        let output_format =
            pick(&j.output_format, &d.output_format).unwrap_or_else(|| "exr".into()).to_ascii_lowercase();
        let blender = normalize_blender_version(&pick(&j.blender, &d.blender).unwrap_or_else(|| "auto".into()))
            .map_err(&err)?;

        if frame_start > frame_end {
            return Err(err(format!("frames start ({frame_start}) is after the end ({frame_end})")));
        }
        if frame_step < 1 || samples < 1 || resolution_x < 1 || resolution_y < 1 {
            return Err(err("frame_step, samples and resolution must be positive".into()));
        }
        if !ENGINES.contains(&engine.as_str()) {
            return Err(err(format!("engine `{engine}` — use cycles or eevee")));
        }
        if !FORMATS.contains(&output_format.as_str()) {
            return Err(err(format!("output_format `{output_format}` — use exr, png, jpeg, tiff or webp")));
        }

        out.push(ResolvedJob {
            name,
            source,
            frame_start,
            frame_end,
            frame_step,
            samples,
            resolution_x,
            resolution_y,
            engine,
            blender,
            output_format,
            fps: j.fps.or(d.fps).unwrap_or(24),
            movie: j.movie.or(d.movie).unwrap_or(false),
            keep: j.keep.or(d.keep).unwrap_or(false),
            name_template: pick(&j.name_template, &d.name_template),
        });
    }
    Ok(out)
}

/// The template used to name downloaded frames when none is given.
pub const DEFAULT_NAME_TEMPLATE: &str = "{name}_{frame:04}.{ext}";

// ---- state ------------------------------------------------------------------

/// What the state file remembers about one submitted job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateJob {
    pub job_id: Uuid,
    pub asset_id: Uuid,
    /// [`ResolvedJob::fingerprint`] at submit time.
    pub fingerprint: String,
    pub submitted_at: String,
    #[serde(default)]
    pub name_template: Option<String>,
}

/// The state file next to the manifest. It is what stops a re-run from
/// submitting (and paying for) the same job twice.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub jobs: BTreeMap<String, StateJob>,
}

/// `dir/fxr-batch.toml` -> `dir/fxr-batch.state.json`.
pub fn state_path(manifest: &Path) -> PathBuf {
    manifest.with_extension("state.json")
}

impl State {
    pub fn load(manifest: &Path) -> Result<Self> {
        let p = state_path(manifest);
        match std::fs::read_to_string(&p) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| Error::Other(format!("{} is not valid: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State { version: 1, jobs: BTreeMap::new() }),
            Err(e) => Err(Error::Other(format!("reading {}: {e}", p.display()))),
        }
    }

    /// Write the state file atomically, so a crash can't leave half a file.
    pub fn save(&self, manifest: &Path) -> Result<()> {
        let p = state_path(manifest);
        let tmp = p.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, text).map_err(|e| Error::Other(format!("writing {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &p).map_err(|e| Error::Other(format!("writing {}: {e}", p.display())))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("fxr-batch-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.blend"), b"BLENDER").unwrap();
        std::fs::write(d.join("b.blend"), b"BLENDER").unwrap();
        d
    }

    #[test]
    fn frames() {
        assert_eq!(parse_frames("1-104").unwrap(), (1, 104));
        assert_eq!(parse_frames(" 5 ").unwrap(), (5, 5));
        assert_eq!(parse_frames("-5-10").unwrap(), (-5, 10));
        assert!(parse_frames("a-b").is_err());
        assert!(parse_frames("").is_err());
    }

    #[test]
    fn defaults_apply_and_jobs_override() {
        let d = tmp();
        let jobs = resolve(
            r#"
            [defaults]
            resolution = [1920, 804]
            samples = 28
            name_template = "{name}_{frame:04}.{ext}"
            [[job]]
            name = "s5"
            source = "a.blend"
            frames = "1-104"
            [[job]]
            name = "s6"
            source = "b.blend"
            frames = "1-84"
            samples = 52
            "#,
            &d,
            50,
        )
        .unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!((jobs[0].resolution_x, jobs[0].resolution_y), (1920, 804));
        assert_eq!((jobs[0].samples, jobs[1].samples), (28, 52));
        assert_eq!((jobs[0].frame_start, jobs[0].frame_end), (1, 104));
        assert_eq!(jobs[0].frame_count(), 104);
        assert_eq!(jobs[0].output_format, "exr");
        assert_eq!(jobs[0].blender, "auto");
        assert!(jobs[0].source.ends_with("a.blend"));
        assert_eq!(jobs[1].name_template.as_deref(), Some("{name}_{frame:04}.{ext}"));
        assert_ne!(jobs[0].fingerprint(), jobs[1].fingerprint());
        assert_eq!(jobs[0].fingerprint(), jobs[0].clone().fingerprint());
    }

    #[test]
    fn bad_manifests_are_refused_before_any_network_call() {
        let d = tmp();
        let one = |body: &str| resolve(&format!("[[job]]\n{body}"), &d, 50).unwrap_err().to_string();
        assert!(one("name='x'\nsource='a.blend'").contains("frames"));
        assert!(one("name='x'\nsource='missing.blend'\nframes='1-2'").contains("not found"));
        assert!(one("name='a b'\nsource='a.blend'\nframes='1-2'").contains("letters"));
        assert!(one("name='../x'\nsource='a.blend'\nframes='1-2'").contains("letters"));
        assert!(one("source='a.blend'\nframes='1-2'").contains("name"));
        assert!(one("name='x'\nframes='1-2'").contains("source"));
        assert!(one("name='x'\nsource='a.blend'\nframes='9-2'").contains("after"));
        assert!(one("name='x'\nsource='a.blend'\nframes='1-2'\nengine='luxcore'").contains("engine"));
        assert!(one("name='x'\nsource='a.blend'\nframes='1-2'\noutput_format='gif'").contains("output_format"));
        assert!(one("name='x'\nsource='a.blend'\nframes='1-2'\nblender='2.93'").contains("unknown Blender"));
        // a typo'd key is an error, not silently ignored
        assert!(one("name='x'\nsource='a.blend'\nframes='1-2'\nsampels=3").contains("sampels"));
        assert!(resolve("", &d, 50).unwrap_err().to_string().contains("no [[job]]"));
        assert!(resolve("[defaults]\nname='x'\n[[job]]\nname='y'", &d, 50).is_err());
    }

    #[test]
    fn duplicate_names_and_too_many_jobs() {
        let d = tmp();
        let job = "[[job]]\nname='x'\nsource='a.blend'\nframes='1-2'\n";
        let e = resolve(&format!("{job}{job}"), &d, 50).unwrap_err().to_string();
        assert!(e.contains("another job"), "{e}");

        let many: String = (0..51)
            .map(|i| format!("[[job]]\nname='j{i}'\nsource='a.blend'\nframes='1-2'\n"))
            .collect();
        let e = resolve(&many, &d, 50).unwrap_err().to_string();
        assert!(e.contains("51") && e.contains("--max-jobs"), "{e}");
        assert_eq!(resolve(&many, &d, 51).unwrap().len(), 51);
    }

    #[test]
    fn asset_ids_need_no_file() {
        let d = tmp();
        let id = Uuid::new_v4();
        let jobs = resolve(&format!("[[job]]\nname='x'\nsource='{id}'\nframes='1'"), &d, 50).unwrap();
        assert_eq!(jobs[0].asset_id(), Some(id));
    }

    #[test]
    fn state_round_trips_next_to_the_manifest() {
        let d = tmp();
        let manifest = d.join("fxr-batch.toml");
        assert_eq!(state_path(&manifest), d.join("fxr-batch.state.json"));
        assert!(State::load(&manifest).unwrap().jobs.is_empty());
        let mut s = State { version: 1, jobs: BTreeMap::new() };
        s.jobs.insert(
            "s5".into(),
            StateJob {
                job_id: Uuid::new_v4(),
                asset_id: Uuid::new_v4(),
                fingerprint: "abc".into(),
                submitted_at: "2026-12-02T00:00:00Z".into(),
                name_template: None,
            },
        );
        s.save(&manifest).unwrap();
        let back = State::load(&manifest).unwrap();
        assert_eq!(back.jobs["s5"].fingerprint, "abc");
        assert_eq!(back.jobs["s5"].job_id, s.jobs["s5"].job_id);
    }
}
