# Use FXRender from Claude or Grok (MCP)

`fxr mcp` is a local [Model Context Protocol](https://modelcontextprotocol.io) server. Claude Desktop, Claude Code, and Grok start it, then call its tools. It is not a website. The chat on claude.ai cannot see a `.blend` on your disk.

Source: [https://github.com/technoblobs/fxrender-client](https://github.com/technoblobs/fxrender-client)

The server uses the same login as the `fxr` command. Create that token first. It is shown once.

## 1. Create an API token

1. Sign in at [https://fxrender.com](https://fxrender.com).
2. Open [API tokens](https://fxrender.com/app/profile) on your profile.
3. Choose **New token**. Name it so you can tell it apart later, for example `claude-mcp`. Leave **Expires** on **Never**, or pick 30 days, 90 days, or 1 year.
4. Choose **Create token**.
5. Copy the value. It starts with `fxr_live_`. The page will not show it again. If you lose it, revoke that row and create another. An account can have two active tokens.

Use the copied value in one of these ways:

- Run `fxr login` in the next step and paste it when asked. The CLI stores it in the system keychain. Claude Desktop, Claude Code, and Grok then pick it up with no token in their config.
- Or skip the keychain and set `FXRENDER_TOKEN` to that same value in the MCP config in section 3, 4, or 5. Do not pass the token on the `claude mcp add` or `grok mcp add` command line. It would be stored in the shell history.

## 2. Download `fxr` and sign in

Download the latest build from the [releases page](https://github.com/technoblobs/fxrender-client/releases/latest). Pick the archive for your machine:

| Machine | Archive | Binary inside |
|---|---|---|
| Mac, Apple silicon | `fxr-macos-aarch64.tar.gz` | `fxr-macos-aarch64/fxr` |
| Mac, Intel | `fxr-macos-x86_64.tar.gz` | `fxr-macos-x86_64/fxr` |
| Linux x86_64 | `fxr-linux-x86_64.tar.gz` | `fxr-linux-x86_64/fxr` |
| Windows x86_64 | `fxr-windows-x86_64.tar.gz` | `fxr-windows-x86_64/fxr.exe` |

Unpack it, then sign in with the token from step 1. On a Mac with Apple silicon:

```bash
curl -L -o fxr-macos-aarch64.tar.gz \
  https://github.com/technoblobs/fxrender-client/releases/latest/download/fxr-macos-aarch64.tar.gz
tar -xzf fxr-macos-aarch64.tar.gz
chmod +x fxr-macos-aarch64/fxr
./fxr-macos-aarch64/fxr login
./fxr-macos-aarch64/fxr whoami
```

Use the matching archive name on Linux. On Windows, unpack `fxr-windows-x86_64.tar.gz` and run `fxr-windows-x86_64\fxr.exe login`.

`whoami` must print your account before you continue. Paste the token from step 1 at the login prompt. If the keychain prompt fails, skip `fxr login` and put that same token in `FXRENDER_TOKEN` in the client config below.

The path you give Claude, Claude Code, or Grok is the unpacked `fxr` (or `fxr.exe`), not a folder. For the example above that is the absolute path of `fxr-macos-aarch64/fxr`.

### Optional: build from source

You do not need Rust for the release binary. To compile it yourself, from a clone of the repository:

```bash
git clone https://github.com/technoblobs/fxrender-client.git
cd fxrender-client
cargo build -p fxr --release
./target/release/fxr login
./target/release/fxr whoami
```

That binary is `fxrender-client/target/release/fxr`. On Windows it is `target\release\fxr.exe`. Point the MCP config at that path instead of the downloaded one.

## 3. Claude Desktop

Quit Claude Desktop completely, then edit the config file:

| System | File |
|---|---|
| macOS | `~/Library/Application Support/Claude/claude_desktop_config.json` |
| Windows | `%APPDATA%\Claude\claude_desktop_config.json` |
| Linux | `~/.config/Claude/claude_desktop_config.json` |

Create the file if it does not exist. Merge this into any `mcpServers` you already have. Use the absolute path of the `fxr` binary from step 2:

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

If Claude cannot read the macOS keychain (common when the app is opened from the Dock), pass the token in the config instead of running `fxr login`:

```json
{
  "mcpServers": {
    "fxrender": {
      "command": "/absolute/path/to/fxr",
      "args": ["mcp"],
      "env": {
        "FXRENDER_TOKEN": "fxr_live_..."
      }
    }
  }
}
```

Do not commit that file. The token is a secret.

Open Claude Desktop again. In a new chat, the tools menu should list `fxrender`. A first message that checks the connection:

```text
Use the fxrender tools. Call whoami and tell me the remaining GPU time. Do not render anything.
```

## 4. Claude Code

In a terminal, from any directory:

```bash
claude mcp add --transport stdio --scope user fxrender -- /absolute/path/to/fxr mcp
```

`--scope user` makes it available in every project. Omit it to add the server only to the current project (`.mcp.json`).

Check it:

```bash
claude mcp list
```

Start `claude` and ask the same `whoami` question as above.

To pass a token without the keychain, add the server from a project `.mcp.json` instead:

```json
{
  "mcpServers": {
    "fxrender": {
      "command": "/absolute/path/to/fxr",
      "args": ["mcp"],
      "env": {
        "FXRENDER_TOKEN": "fxr_live_..."
      }
    }
  }
}
```

Keep that file out of git if it contains the token.

## 5. Grok

Grok reads Claude Code's user MCP config. If `claude mcp list` already shows `fxrender`, open Grok and run:

```bash
grok mcp list
```

When `fxrender` is missing, add it for every project:

```bash
grok mcp add --scope user fxrender -- /absolute/path/to/fxr mcp
```

That writes `~/.grok/config.toml` (`%USERPROFILE%\.grok\config.toml` on Windows). Omit `--scope user` only when you want the server in the current project's `.grok/config.toml`.

Check the handshake:

```bash
grok mcp doctor fxrender
```

Start Grok in a folder that contains the `.blend` and ask the same `whoami` question as above. In the Grok terminal UI, `/mcps` lists the server after it connects.

If Grok cannot read the keychain, add the token in that same file. Do not pass it on the `grok mcp add` command line. It would be stored in the shell history.

```toml
[mcp_servers.fxrender]
command = "/absolute/path/to/fxr"
args = ["mcp"]

[mcp_servers.fxrender.env]
FXRENDER_TOKEN = "fxr_live_..."
```

Do not commit a project `.grok/config.toml` that contains the token.

## 6. Ask it to render

Give the assistant a path on this machine and a folder for the frames. It cannot render a file that exists only in the chat.

```text
Use fxrender. Render frame 1 of /Users/me/Downloads/shot.blend as a PNG.
Poll job_status until it finishes, then download_job into /Users/me/Downloads/mcp-test.
```

`render_file` only submits the job and returns a `job_id`. The assistant must poll `job_status` (about every 15 seconds) and then call `download_job`. A GPU may sit in queue for several minutes before the first pixel.

## Tools

| Tool | What it does |
|---|---|
| `whoami` | Account and remaining GPU time |
| `estimate` | Time and cost before a render |
| `render_file` | Upload a local `.blend` or `.zip`, or reuse an `asset_id`, and submit a job |
| `job_status` | Status of that job |
| `job_logs` | Recent log lines |
| `download_job` | Save finished frames into a local folder |
| `cancel_job` | Stop a live job |
| `make_movie` | Encode a movie from the stills (no extra GPU charge) |
| `list_jobs` | Recent jobs |
| `list_assets` | Uploads kept in the library |

## Limits

- `render_file` accepts `blender_version`: `4.2`, `4.5`, `5.0`, `5.3`, or `5.3-alpha`. If you omit it, `fxr` reads the file header and sends `5.3` for a 5.3 file. Pass `5.3-alpha` only for an alpha build. 5.3 Alpha leaves FXRender at the end of November 2026.
- Engine defaults to **Cycles**. Pass `engine: eevee` only when you want Eevee.
- If you omit the frame range, `render_file` renders the whole scene range from inspect, not a single frame. Say the frame numbers in the prompt.
- Default output is EXR. Ask for `png`, `jpeg`, `tiff`, or `webp` when you want those. Download TIFF/PNG/JPEG with `kind` `converted`. EXR is `kind` `original`.
- The scene must contain a camera. The farm rejects a file that has none.
- Each render spends GPU time on the account from `whoami`.

## If it does not connect

- The `command` path must be absolute. `fxr` on your shell `PATH` is not enough for Claude Desktop or Grok.
- Restart Claude Desktop after every config edit. Reloading the window is not enough. In Grok, run `grok mcp doctor fxrender` after saving `config.toml`.
- `whoami` returning `not logged in` means the keychain was empty and `FXRENDER_TOKEN` was not set.
- Do not run `fxr mcp` in a terminal yourself. It speaks JSON-RPC on stdin and will look stuck.
