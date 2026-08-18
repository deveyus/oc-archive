# oc-archive

Full-text search over your opencode and pi conversation history.

`oc-archive` reads opencode session databases and pi journals, builds a
local `tantivy` BM25 index, and serves it as a web UI and an MCP stdio
server. It is a read-scale archive: it never edits your transcripts,
keeps a permanent cursor per source, and syncs incrementally.

```
opencode *.db ─┐
               ├─▶ oc-archive ── index (tantivy) ──▶ web UI  http://127.0.0.1:8620
pi sessions  ──┘                                    └─▶ MCP stdio server (for agents)
```

## Install

`oc-archive` is a Nix flake. Add it as an input:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    oc-archive.url = "path:/path/to/opencode-archive";
  };
}
```

A `github:` input will work once the project has a remote; today use a
path to your checkout.

Enable it system-wide with the NixOS module:

```nix
{
  inputs.oc-archive.url = "path:/path/to/opencode-archive";

  outputs = { nixpkgs, oc-archive, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      modules = [
        oc-archive.nixosModules.default
        {
          services.opencode-archive.enable = true;
          services.opencode-archive.data_dir = "/var/lib/opencode";
          services.opencode-archive.sync_interval = 300;
        }
      ];
    };
  };
}
```

Or per-user with the home-manager module:

```nix
{
  programs.opencode-archive.enable = true;
  programs.opencode-archive.data_dir = "~/.local/share/opencode";
  programs.opencode-archive.pi_dir = "~/.pi/agent/sessions";
}
```

The modules install the binary and write a JSON config file it reads at
startup. Set no options and no file is written; the built-in defaults
apply unchanged.

| Module option   | Type | Meaning |
|-----------------|------|---------|
| `data_dir`      | path | opencode data directory |
| `pi_dir`        | path | pi journal directory |
| `index_dir`     | path | tantivy index directory |
| `sync_interval` | int  | seconds between sync passes |

Not on Nix? Build with `cargo build --release`, or drop a JSON config in
place and let the binary find it; no module involved.

## Install: For Agents

This section is for the model consuming the archive, and for whoever
wires that model up.

`oc-archive` exposes an MCP server over stdio. MCP is a convention: the
client starts `oc-archive serve-mcp` as a child process and speaks JSON-RPC
to it on stdin/stdout. Nothing is served over a network socket. The
module installs the binary; you wire the server yourself, from your
client's config.

A client (opencode, a code assistant, whatever) configuration looks like:

```json
{
  "mcp": {
    "archive": {
      "type": "stdio",
      "command": "oc-archive",
      "args": ["serve-mcp"]
    }
  }
}
```

Give the server read access to the transcripts it should index. Defaults
assume a normal desktop layout:

- data dir: `~/.local/share/opencode`
- pi dir: `~/.pi/agent/sessions`
- index: `~/.local/share/opencode-archive/index`
- sync: every 300s

If the transcripts live elsewhere (a shared server, a container), set
them via the config file or flags before the agent first connects.

The server advertises these tools:

| Tool          | What it does |
|---------------|--------------|
| `search`      | Full-text search with BM25 + recency decay. Filters: `part_type`, `role`, `agent`, `tool_name`, `session_id`, `directory`, `source` (`opencode`\|`pi`), `date_from`/`date_to`. Query syntax supports phrases and `field:term`. |
| `get_part`    | One archived part verbatim, by `part_id`. |
| `get_session` | A session's parts newest-first, for verbatim context recovery. |
| `sessions`    | List sessions, most recently active first. |
| `status`      | Index health: document count, size, per-source watermark. |
| `sync`        | Run one incremental sync now. |

Model guidance for using the archive:

- You have no default memory of older work. Ask `status` first to see the
  watermark and document count.
- Prefer `search` with a `recency: true` flag and a narrow `date_from` to
  recent work; results are ranked by recency-blended BM25. Queries parse
  `"exact phrase"`, `field:term`, and fuzzy terms with `~`.
- Concreteness wins. A tool name, a session id, or a quoted string names
  the right part far better than a topic sentence.
- Use `get_part` for verbatim text you must quote, `get_session` when you
  need the surrounding turn. Weigh recency; a hit can come from stale
  context. When in doubt check the `date` on a hit.

## Configuration

The binary reads JSON. Keys are independent; a partial file is valid and
missing keys fall back to defaults:

```json
{
  "data_dir": "/var/lib/opencode",
  "sync_interval": 300
}
```

Search order, first existing file wins:

1. `$OC_ARCHIVE_CONFIG`
2. `$XDG_CONFIG_HOME/oc-archive/config.json`
3. `/etc/oc-archive/config.json`

Precedence: command-line flags beat the config file, which beats the
built-in default. `--data-dir X` implies `X/index` unless `index_dir` is
given. Run `oc-archive check-config` to print the resolved values.

## Usage

```console
$ oc-archive serve-web                 # web UI on http://127.0.0.1:8620
$ oc-archive serve-web --port 9000
$ oc-archive serve-mcp                 # stdio MCP server
$ oc-archive sync                      # one incremental pass
$ oc-archive index                     # full rebuild
$ oc-archive check-config              # effective configuration
```

The web UI exposes the same search as the MCP server, plus a source
filter (opencode / pi) and a per-hit badge.

## Development

```console
$ nix develop        # enter the dev shell
$ cargo build
$ nix flake check    # builds the package and runs evaluative checks
```

The Nix module serializes options to JSON; verify that serialization
without booting a framework:

```console
$ nix eval --impure --file nix/test-eval.nix fullJson
```

## License

LGPL-3.0-or-later. See `LICENSE`.