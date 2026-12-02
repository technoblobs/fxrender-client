# fxr — FXRender CLI

Command-line client for [FXRender](https://fxrender.com). Upload a `.blend` (or `.zip`), render it on GPUs, stream logs, and download frames from a terminal.

Source: [https://github.com/technoblobs/fxrender-client](https://github.com/technoblobs/fxrender-client)

```bash
git clone https://github.com/technoblobs/fxrender-client.git
cd fxrender-client
```

The CLI and the [desktop app](../gui/README.md) share the same login. Sign in with either one and the other picks it up.

**API:** `https://api.fxrender.com/v1`

---

## 1. Create an access token

Tokens are not created by this CLI. Create them on the website:

1. Open [https://fxrender.com](https://fxrender.com) and sign in.
2. Open [API tokens](https://fxrender.com/app/profile) on your profile.
3. Choose **New token**, name it, then **Create token**. Copy it immediately — it is shown **once**.
4. It looks like `fxr_live_…`. Treat it like a password. An account can have two active tokens.

If you lose it, revoke it on the site and create a new one. Then run `fxr login` again.

---

## 2. Requirements

- [Rust](https://rustup.rs/) 1.77 or newer (`rustc` and `cargo` on your `PATH`)
- A C linker, which the Rust installer sets up (see below)
- A working network path to `https://api.fxrender.com`
- macOS, Windows, or Linux (desktop Linux with a secret service for login)

No Blender install is required on your machine. Rendering happens on the farm. You do not need to learn Rust. `cargo` is only the command that compiles `fxr`.

### Install Rust

Use [rustup](https://rustup.rs/). Skip this if `cargo --version` already prints 1.77 or newer.

macOS or Linux, in a terminal:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Accept the defaults. Then open a new terminal so `cargo` is on your `PATH`.

Windows: download and run `rustup-init.exe` from [https://rustup.rs](https://rustup.rs). When it asks for a C++ build tool, accept the Visual Studio Build Tools install. Close the terminal and open a new one.

Check:

```bash
rustc --version
cargo --version
```

Both commands must be found. If the shell says `cargo: command not found`, the terminal was opened before rustup finished. Open a new one.

A linker is required to finish the build:

| OS | What provides it |
|---|---|
| macOS | Xcode Command Line Tools. If the build says `linker cc not found`, run `xcode-select --install`. |
| Windows | The Visual Studio Build Tools that rustup offered. |
| Linux | A C compiler. On Ubuntu or Debian: `sudo apt install build-essential pkg-config`. |

---

## 3. Compile

From the **workspace root** (`fxrender-client/`), not from `cli/`:

```bash
cargo build -p fxr --release
```

The binary is always written to the workspace `target/` directory:

| OS | Path |
|---|---|
| macOS / Linux | `fxrender-client/target/release/fxr` |
| Windows | `fxrender-client\target\release\fxr.exe` |

There is **no** `cli/target/`. If you are inside `cli/` and just built, run:

```bash
../target/release/fxr --help
```

Optional — put it on your `PATH`:

```bash
# macOS / Linux
sudo cp target/release/fxr /usr/local/bin/fxr

# Windows (PowerShell, run from the workspace)
Copy-Item .\target\release\fxr.exe $env:USERPROFILE\bin\fxr.exe
```

Confirm:

```bash
fxr --help
fxr --version
```

---

## 4. Sign in

```bash
fxr login
# paste: fxr_live_...
```

Non-interactive:

```bash
fxr login --token 'fxr_live_...'
fxr login --token 'fxr_live_...' --api-url https://api.fxrender.com/v1
```

Check the account:

```bash
fxr whoami
fxr usage
```

Sign out:

```bash
fxr logout
```

### Where login is stored

| | Location |
|---|---|
| Token | OS credential store (not a file) |
| API URL | config file |

| OS | Config file | Token store |
|---|---|---|
| macOS | `~/Library/Application Support/fxrender-client/config.json` | Keychain, service `fxrender-client` |
| Windows | `%APPDATA%\fxrender-client\config.json` | Credential Manager |
| Linux | `~/.config/fxrender-client/config.json` | Secret Service (GNOME Keyring / KWallet) |

`fxr` never prints the token. `whoami` only shows name, email, and quota.

The desktop app uses this same store. Signing in with either one signs in the other, on that computer.

### Why a keyring, not an encrypted file

The token is a secret. The operating system keyring is the right place on a machine you use by hand:

| OS | What locks the token |
|---|---|
| macOS | Keychain. Service `fxrender-client`, account `default`. |
| Windows | Credential Manager, same service and account. |
| Linux desktop | Secret Service. GNOME Keyring or KWallet provide it. |

`fxr` does not encrypt the token with a key built into the program. That key would ship inside every copy of the binary, so anyone with the file and the binary could read the token. A private file that "only `fxr` can decrypt" is not protection.

`fxr logout` deletes the keyring entry. It does not revoke the token on the website. Revoke a leaked token at [fxrender.com](https://fxrender.com) → API Tokens.

### Run on a server

A server has no unlocked keyring, so `fxr login` cannot save a token there. Do not copy the macOS keychain. Pass the token in the environment for that process. It is not written to disk.

```bash
export FXRENDER_TOKEN='fxr_live_...'
# optional, if you are not using the public API
export FXRENDER_API_URL='https://api.fxrender.com/v1'

fxr whoami
fxr render /path/shot.blend --frame-start 1 --frame-end 1 --output-format png --follow
fxr jobs files <job-id> --download /var/fxrender/out
```

`FXRENDER_TOKEN` is used instead of the keyring when it is set. Unset it, or leave it empty, to use the keyring again. Put the export in the service unit, CI secret, or secret manager that starts the job. Do not commit it, and do not pass it as a command-line argument (`fxr login --token` lands in shell history).

A systemd service can take the token from a root-only file without `fxr` storing anything:

```ini
[Service]
EnvironmentFile=/etc/fxrender/token.env
ExecStart=/usr/local/bin/fxr render /data/shot.blend --frame-start 1 --frame-end 1 --follow
```

`/etc/fxrender/token.env` contains one line, `FXRENDER_TOKEN=fxr_live_...`, and is mode `0600`. That file is the server's secret store. `fxr` only reads the variable.

---

## 5. Typical workflow

```bash
fxr whoami
fxr render shot.blend --frame-start 1 --frame-end 10 --follow
fxr jobs list
fxr jobs files <job-id> --download ./out
```

`render` uploads the file (unless you pass an existing asset UUID), creates the job, and with `--follow` streams logs until it finishes (and exits non-zero if the job didn't complete).

To wait and download in one step, use `fxr jobs wait <job-id> --download ./out`. For several files at once, see [§7b Batch](#7b-batch-many-jobs-from-one-file).

Split steps (reuse one upload for several jobs):

```bash
fxr upload shot.blend --keep
fxr estimate --asset <asset-id> --frame-start 1 --frame-end 48
fxr render <asset-id> --frame-start 1 --frame-end 48 --follow
fxr jobs files <job-id> --download ./out
```

---

## 6. Commands

Global flags: `--json` for machine-readable output and `--quiet` / `-q` to print only an id, on any command. See [§7 Scripting](#7-scripting).

### Account

| Command | What it does |
|---|---|
| `fxr login` | Save a token from [fxrender.com](https://fxrender.com) |
| `fxr logout` | Remove the saved token |
| `fxr whoami` | Name, email, remaining GPU time, storage |
| `fxr usage` | GPU-second ledger (`--page`, `--page-size`) |
| `fxr config show` | Print the API base URL |
| `fxr config set-url URL` | Change the API base URL |

### Upload

```bash
fxr upload shot.blend
fxr upload shot.blend --keep
fxr upload packed.zip --keep
```

Without `--keep`, the upload is **ephemeral**: not listed for long, deleted after a grace period once jobs using it finish. `--keep` stores it on the shelf like a web upload.

Identical bytes (SHA-256) are reused — the CLI will say it skipped the upload.

### Estimate

```bash
fxr estimate --asset <uuid> --frame-start 1 --frame-end 48
fxr estimate --asset <uuid> --frame-end 48 --samples 256 --resolution-x 1920 --resolution-y 1080
```

### Render

`source` is a local `.blend`/`.zip` **or** an existing asset UUID.

```bash
fxr render shot.blend --frame-start 1 --frame-end 10 --follow
fxr render shot.blend --frame-end 48 --output-format exr --movie --follow
fxr render <asset-id> --frame-start 1 --frame-end 10 --keep
```

| Flag | Default | Meaning |
|---|---|---|
| `--frame-start` | `1` | First frame |
| `--frame-end` | `1` | Last frame (a bare `fxr render file.blend` is **one frame**) |
| `--frame-step` | `1` | Step |
| `--resolution-x` / `--resolution-y` | `1920` / `1080` | Resolution |
| `--samples` | `128` | Cycles samples |
| `--engine` | `cycles` | `cycles` or `eevee` |
| `--output-format` | `exr` | `exr`, `png`, `jpeg`, `tiff`, `webp` |
| `--fps` | `24` | Used if you encode a movie |
| `--movie` | off | Encode a movie when stills finish (no extra GPU bill) |
| `--follow` | off | Stream logs until the job ends |
| `--keep` | off | Keep the uploaded source on the shelf |
| `--dry-run` | off | Upload and estimate, then stop. No job is created and nothing is billed |

Blender version defaults to **auto**: `fxr` reads the file header and sends `4.2`, `4.5`, `5.0`, or `5.3`. Override with `--blender 4.2`, `--blender 4.5`, `--blender 5.0`, `--blender 5.3`.

If the farm has no build of the version the scene was saved in, `auto` picks the **nearest newer one** (a newer Blender opens an older file) and prints a warning on stderr, for example `a.blend was saved in Blender 5.1 … Using 5.3`. Pass `--blender` to choose something else. A scene newer than every farm build uses the newest. `fxr` reads both plain and zstd-compressed `.blend` files (what Blender writes with "Compress" on). If the header still can't be read (for example a `.zip`, which holds the scene inside), it uses 4.5 and says so; pass `--blender` (or `blender = "5.3"` in a batch manifest) to choose.

Unlike the desktop Watch tab, the CLI does **not** default to the scene’s frame range. Always pass `--frame-start` and `--frame-end` for a sequence.

Frames 1–10 as linear EXR:

```bash
fxr render hummer.blend --frame-start 1 --frame-end 10 --output-format exr --follow
```

PNG instead of EXR:

```bash
fxr render shot.blend --frame-end 48 --output-format png --follow
```

### Assets

```bash
fxr assets list
fxr assets show <asset-id>
fxr assets rm <asset-id>
```

Ephemeral uploads do not stay in `assets list` unless you used `--keep`.

### Jobs

```bash
fxr jobs list
fxr jobs list --status running
fxr jobs show <job-id>
fxr jobs cancel <job-id>
fxr jobs logs <job-id>
fxr jobs logs <job-id> --follow
fxr jobs logs <job-id> --n 800
fxr jobs movie <job-id> --format mp4 --fps 24
fxr jobs wait <job-id>
```

Job statuses include `queued`, `provisioning`, `downloading`, `rendering`, `converting`, `uploading`, `completed`, `failed`, `cancelled`, `insufficient_quota`.

### Download results

```bash
fxr jobs files <job-id>
fxr jobs files <job-id> --download ./out
```

`--download` creates the directory if needed. Default `--kind original`:

| `--kind` | What is downloaded |
|---|---|
| `original` (default) | EXR masters. If the job has no EXR (it was rendered as PNG/JPEG/etc.), converted stills. **Never** the source `.blend` or zip archive |
| `exr` | Same as `original` |
| `converted` | PNG / JPEG / TIFF / WebP stills only |
| `movie` | Encoded movie only |
| `all` | Everything, including the `.blend` and zip |

The farm labels PNG/JPEG output as `converted`. Only `--output-format exr` produces `kind=exr` originals.

Wait until `fxr jobs show <id>` says `completed` before downloading.

Naming, parallelism and re-runs:

```bash
fxr jobs files <job-id> --download ./out --name-template 's5_{frame:04}.{ext}'
fxr jobs files <job-id> --download ./out --parallel 8
```

| Option | What it does |
|---|---|
| `--name-template` | Names each file locally. Placeholders: `{frame}` and `{frame:04}` (the frame number, zero-padded to 4), `{index}` / `{index:03}` (position in the sorted list, from 1), `{name}` (the source `.blend` name without its extension), `{stem}`, `{ext}` and `{filename}` (the server's name). Without it, files keep the server's names. |
| `--parallel N` | Files downloaded at once. Default 4. |

- The frame number comes from the API; if a file has none, the last number in its name is used.
- A template can't write outside the download folder, and two files can't end up with the same name. Both are refused before anything is downloaded.
- **Re-runs are cheap.** A file that is already there with the right size is skipped, so running the same command again only fetches what is missing.
- Each file is streamed to disk as `name.part` and renamed when complete, checked against the size the API reports, and retried up to 4 times with a fresh signed URL. One failed file doesn't stop the others; the command lists failures and exits `1`.


If you did not pass `--movie` at create time:

```bash
fxr jobs movie <job-id> --format mp4
# wait until the conversion finishes, then
fxr jobs files <job-id> --download ./out --kind movie
```

---

## 7. Scripting

### Reading output: `--json` and `--quiet`

`--json` works on every command.

- **stdout holds exactly one JSON document and nothing else.** Progress messages (`uploading…`, `checking the file…`, download progress) go to **stderr**, so `json.loads(stdout)` always works.
- `fxr render … --follow --json` is the exception: it prints **JSON Lines**, one object per line, each with a `type` of `job` (the created job), `log`, or `result` (the final status).

`--quiet` / `-q` prints only the id, for shell scripts:

```bash
job=$(fxr render shot.blend --frame-end 48 --quiet)     # just the job id
asset=$(fxr upload shot.blend --quiet)                  # just the asset id
```

`--json` output leaves out the farm's internal scheduling details (which machine or provider ran a job, worker and chunk counts), even if the API sends them. What remains is what you need: `status`, `message`, `frames_done`, `frames_total`, `eta_seconds`, `billed_seconds` and the job's settings.

`--quiet` hides progress messages but not warnings or errors. `--json` wins if both are given. For `render --dry-run`, `--quiet` prints the estimated seconds.

```bash
fxr whoami --json
fxr render shot.blend --frame-end 10 --json     # job object, plus "job_id"
fxr jobs list --json
fxr jobs files <job-id> --json
```

### Exit status

| Code | Meaning |
|---|---|
| `0` | Success. For `render --follow`, `jobs wait` and `batch wait`: the job(s) **completed** |
| `1` | An error, or a job that `failed`, was `cancelled`, or ran out of render time (`insufficient_quota`), or a download that had failed files. The reason is printed on stderr |
| `2` | `jobs wait` / `batch wait`: `--timeout` passed while the job was still running. The job keeps running on the farm |

Errors print to stderr as `error: …`.

### Waiting for a job

```bash
fxr jobs wait <job-id>                          # block until it finishes
fxr jobs wait <job-id> --download ./out         # then download the frames
fxr jobs wait <job-id> --interval 10 --timeout 3600
```

`wait` checks the job every `--interval` seconds (default 10, minimum 2) and prints the status and frame count to stderr. `--timeout 0` (the default) waits as long as it takes. A few dropped connections while polling are tolerated.

`--download DIR` runs **only if the job completed**, using the same `--kind`, `--name-template` and `--parallel` options as `jobs files`. A failed or cancelled job downloads nothing and exits `1`.

`render --follow` now ends the same way: it exits `1` if the job didn't complete, instead of always `0`.

### Putting it together

```bash
set -e
job=$(fxr render shot.blend --frame-end 48 --samples 64 --quiet)
fxr jobs wait "$job" --download ./frames --name-template 'shot_{frame:04}.{ext}'
```

### Rate limits

The API allows 60 writes (uploads, job creation, cancel) and 600 reads per minute per token. If a request gets `429`, `fxr` waits for the server's `Retry-After` and tries again, up to 5 times, and says so on stderr.

---

## 7b. Batch: many jobs from one file

`fxr batch` submits several jobs from a TOML manifest and tracks them together. It makes no new API calls of its own: it uploads, estimates and creates each job with the same calls `fxr render` uses, one after another.

### The manifest

```toml
# fxr-batch.toml
[defaults]                      # applies to every job unless the job overrides it
blender       = "auto"
engine        = "cycles"
output_format = "exr"
resolution    = [1920, 804]
samples       = 28
fps           = 24
name_template = "{name}_{frame:04}.{ext}"   # used when downloading

[[job]]
name    = "shot5"                # letters, digits . _ -  (max 64), unique
source  = "build/shot5.blend"    # relative to this file; or an asset id
frames  = "1-104"                # "1-104" or "5"

[[job]]
name    = "shot6"
source  = "build/shot6.blend"
frames  = "1-84"
samples = 52                     # overrides the default
```

Every field below may appear in `[defaults]` or in a `[[job]]`; a job's own value wins. `name` and `source` are per job only.

| Field | Default | Notes |
|---|---|---|
| `name` | — | Required. Used in the state file and for `{name}` in file names |
| `source` | — | Required. A `.blend`/`.zip` (path relative to the manifest) or an existing asset id |
| `frames` | — | Required unless `frame_start` and `frame_end` are set. `"1-104"` or `"5"` |
| `frame_start`, `frame_end` | — | Alternative to `frames` |
| `frame_step` | `1` | |
| `samples` | `128` | |
| `resolution` | `[1920, 1080]` | `[width, height]` |
| `engine` | `cycles` | `cycles` or `eevee` |
| `blender` | `auto` | `auto`, `4.2`, `4.5`, `5.0`, `5.3` |
| `output_format` | `exr` | `exr`, `png`, `jpeg`, `tiff`, `webp` |
| `fps` | `24` | |
| `movie` | `false` | Encode a movie when stills finish |
| `keep` | `false` | Keep the upload on the shelf |
| `name_template` | `{name}_{frame:04}.{ext}` | For downloads |

A misspelled key (`sampels = 3`) is an error, not silently ignored.

### Submit

```bash
fxr batch submit fxr-batch.toml --dry-run    # upload + estimate each job, print the total, stop
fxr batch submit fxr-batch.toml              # submit
fxr batch submit fxr-batch.toml --json       # one JSON document with every job id
```

What it does, in order:

1. **Checks the manifest offline**: valid fields, unique names, source files exist, and **no more than 50 jobs** (raise with `--max-jobs N`). A bad manifest fails before anything is uploaded.
2. Uploads each source (identical files are reused, and a file shared by several jobs is uploaded once), waits for the scene check, and **estimates** every job.
3. Prints each estimate and the total. If the total is **more than your remaining render time**, it warns, and asks `Submit anyway? [y/N]` in a terminal. With no terminal it refuses unless you pass `--yes`.
4. Creates the jobs **one at a time, about one every 1.2 seconds**, which stays under the API's write limit. A `429` is waited out automatically.

One job failing to submit doesn't stop the rest; it is marked `error` in the output and the command exits `1`.

With `--json`, stdout is one document:

```json
{
  "jobs": [
    {"name": "shot5", "status": "submitted", "job_id": "…", "asset_id": "…", "estimate_seconds": 1040, "message": null},
    {"name": "shot6", "status": "skipped",   "job_id": "…", "asset_id": "…", "estimate_seconds": null, "message": "already submitted"}
  ],
  "estimate_seconds": 1040, "estimate_seconds_high": 1300, "remaining_seconds": 5000
}
```

`status` is `submitted`, `skipped` (already submitted), `would_submit` (dry run) or `error`. With `--quiet`, only the job ids are printed, one per line.

### Re-running is safe

Submitted jobs are recorded in a **state file** next to the manifest (`fxr-batch.toml` → `fxr-batch.state.json`), saved after every job. Running `submit` again:

- **skips** jobs already submitted, so nothing is billed twice;
- **refuses** a job whose settings changed since it was submitted, and tells you to use `--force` or a new name;
- with `--retry-failed`, also resubmits jobs that ended `failed`, `cancelled` or `insufficient_quota`;
- with `--force`, submits everything again.

Keep the state file with the manifest. Delete it to forget what was submitted.

### Status, wait, fetch

These read job ids from the state file, so they need no ids on the command line.

```bash
fxr batch status fxr-batch.toml
fxr batch wait   fxr-batch.toml --download ./frames       # block, then download everything
fxr batch fetch  fxr-batch.toml --download ./frames       # download what has completed
```

- `batch wait` exits `0` only if **every** job completed, `1` if any did not, `2` on `--timeout`. It prints a one-line summary such as `3 jobs: 2 completed, 1 rendering` whenever it changes. Minimum interval 5 seconds.
- Downloads use each job's `name_template` (or `--name-template` to override), so `shot5` frames land as `shot5_0001.exr`, `shot5_0002.exr`, … in one folder. Files already there are skipped.
- `batch fetch` skips jobs that aren't completed (and exits `1`), so it can be run while others are still rendering.

### Limits

The server has no limit on how many jobs an account may create, so `fxr batch` enforces its own: **50 jobs per manifest**, raised with `--max-jobs`. Estimates are typical, not exact. Render time is billed as the frames render, so a batch that fits your balance on paper can still run short.

---

## 8. Troubleshooting

**`not logged in — run fxr login first`**  
On a desktop, run `fxr login` with a token from [fxrender.com](https://fxrender.com). On a server, set `FXRENDER_TOKEN` instead. There is no keyring to save into.

**`404: Not Found` on `whoami` / `usage`**  
The token is probably fine; the path is wrong or the public API is not serving `/v1/me`. Confirm with:

```bash
curl -s https://api.fxrender.com/v1/me -H "Authorization: Bearer fxr_live_..."
```

A JSON account object means the token works. Rebuild this CLI if your binary is older than the `/me` (no trailing slash) fix.

**`missing field id` on create-job**  
nginx 301’d `POST /v1/jobs` to GET `/v1/jobs/`. Current `fxr` posts to `/jobs/` and does not follow 301/302/303 as GET. Update the binary if you still see this.

**Download is all PNG, no EXR**  
That job was submitted as PNG (older CLI default). Re-render with `--output-format exr`. For that job, `--kind converted` is the stills; there are no EXR files to fetch.

**`warning: … saved in Blender 5.1, which the farm doesn't run`**  
The farm runs 4.2, 4.5, 5.0 and 5.3. `fxr` picked the nearest newer version. Check the first frames, or pass `--blender` to choose.

**`rate limited — waiting Ns before retry`**  
You hit the API's per-minute limit. `fxr` waits and retries by itself; for a large batch this is normal.

**`render --follow` or `jobs wait` exits 1**  
The job did not complete. The status and the farm's message are printed on stderr. `fxr jobs logs <job-id>` shows the render log.

**`error: changed since they were submitted` (batch)**  
You edited a job that `batch submit` already sent. Give it a new `name`, or pass `--force` to send it again.

**Linux: cannot save token**  
A desktop needs GNOME Keyring or KWallet unlocked. A server has neither. Set `FXRENDER_TOKEN` for that process. See [Run on a server](#run-on-a-server).

**Binary not found after build**  
You ran `./target/release/fxr` from `cli/`. Use `../target/release/fxr` or build from the workspace root.

---

## 9. MCP (Cursor / Claude / Grok)

`fxr mcp` is a local Model Context Protocol server on stdio. The assistant must be able to read a `.blend` on disk and write frames to a folder.

Claude Desktop, Claude Code, and Grok setup, including the config files and a first prompt: **[claude-mcp.md](claude-mcp.md)**.

Same login as the CLI and desktop app (`fxr login`, or env `FXRENDER_TOKEN`). Do not pass the token as a tool argument.

Rebuild so you have this binary:

```bash
cargo build -p fxr --release
```

### What the agent can do

| Tool | Role |
|---|---|
| `whoami` | Remaining GPU time, plan |
| `estimate` | Cost/time before spending |
| `render_file` | Upload local path (or `asset_id`) and **submit** a job — returns `job_id`, does not wait |
| `job_status` | Poll until `completed` / `failed` (wait ≥ 5s between calls) |
| `job_logs` | Recent log lines |
| `download_job` | Write originals into a local folder (`kind=original` default; no `.blend`) |
| `cancel_job` | Stop after the current frame |
| `make_movie` | Free encode from finished stills |
| `list_jobs` / `list_assets` | Browse |

Typical agent flow: `whoami` → `estimate` → `render_file` → poll `job_status` → `download_job`.

If `frame_start` / `frame_end` are omitted, `render_file` uses the scene range from inspect (unlike the CLI, which defaults to one frame). Default format is EXR.

### Cursor

Add to Cursor MCP settings (absolute path to **your** `fxr` binary):

```json
{
  "mcpServers": {
    "fxrender": {
      "command": "/absolute/path/to/fxrender-client/target/release/fxr",
      "args": ["mcp"]
    }
  }
}
```

If you prefer not to use the keychain, set `"env": { "FXRENDER_TOKEN": "fxr_live_..." }` to the token from [API tokens](https://fxrender.com/app/profile).

### Claude Desktop

`~/Library/Application Support/Claude/claude_desktop_config.json` (macOS) or the equivalent on Windows:

```json
{
  "mcpServers": {
    "fxrender": {
      "command": "/absolute/path/to/fxr",
      "args": ["mcp"]
    }
  }
}
```

Restart the host after saving. You should see tools named `render_file`, `job_status`, `download_job`.

### Claude Code

```bash
claude mcp add --transport stdio --scope user fxrender -- /absolute/path/to/fxr mcp
claude mcp list
```

### Grok

Grok also reads a Claude Code user server. Add it directly when `grok mcp list` does not show `fxrender`:

```bash
grok mcp add --scope user fxrender -- /absolute/path/to/fxr mcp
grok mcp doctor fxrender
```

Full steps, including a token in the config: **[claude-mcp.md](claude-mcp.md)**.

### Env overrides

| Variable | Meaning |
|---|---|
| `FXRENDER_TOKEN` | Bearer token (skips keychain) |
| `FXRENDER_API_URL` | Default `https://api.fxrender.com/v1` |

Do not type into `fxr mcp` yourself — it speaks JSON-RPC on stdin/stdout. A host process starts it.

---

## 10. Related

- Desktop app (Watch folders, GUI): [`../gui/README.md`](../gui/README.md)
- Public API reference: `public_api/docs/API.md` in the FXRender server repo
- Site: [https://fxrender.com](https://fxrender.com)
