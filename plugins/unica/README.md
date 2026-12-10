# Unica Plugin

Unica models day-to-day 1C:Enterprise development workflows and exposes one
public stdio MCP server named `unica`. Prompt-visible skills call native
`unica.*` tools; bundled analyzers, runners, indexes, and the standards adapter
remain private implementation details.

One plugin directory serves Codex, Claude Code, ZCode, and DeepSeek Harness.
Codex, Claude Code and ZCode use their native manifests and the shared
`.mcp.json`. DeepSeek Harness reads the bundle manifest `package.json` and
`dsh/cordis.patch.yml` to register its tool bridge and skill provider. All
four hosts use the same Unica runtime and `skills/` directory.

## Public installation

Choose Codex CLI, Claude Code 2.1.69 or newer, ZCode Desktop, or DeepSeek Harness
in the [installation guide](https://ingvarconsulting.github.io/unica/#install).
Codex, Claude Code and ZCode require Git 2.31 or newer (2.46 or newer for a partial clone).
Node.js, Python, download utilities, and archive utilities are not consumer
dependencies.

```sh
codex plugin marketplace add IngvarConsulting/unica-marketplace --ref main
codex plugin add unica@unica
```

Open a new Codex task after install or update. Update with:

```sh
codex plugin marketplace upgrade unica
codex plugin remove unica@unica
codex plugin add unica@unica
```

On Claude Code the catalog is added without a ref, and skills appear under the
plugin namespace as `/unica:<skill>`:

```sh
claude plugin marketplace add IngvarConsulting/unica-marketplace
claude plugin install unica@unica
```

Claude Code 2.1.68 and earlier reject the catalog's `git-subdir` source type and
cannot load it at all; 2.1.69 is the first release that accepts it.

### When a host does not show a confirmation

Check the result of the original call. If it stopped before making changes,
start a fresh call from a chat that allows MCP forms. If the result reports
completed steps, continue from that result. If your host cannot show the
question, open a separate MCP client yourself and check the new question
before making a decision.

On macOS and Linux, the [MCP Inspector web client](https://github.com/modelcontextprotocol/inspector)
can launch a separate Unica session. Save a configuration like this one
for the Inspector, with the absolute paths of the installed Unica plugin
and the project.

```json
{
  "mcpServers": {
    "unica-confirmation": {
      "command": "sh",
      "args": ["/path/to/unica/bootstrap/launch.sh", "/path/to/unica"],
      "cwd": "/path/to/project",
      "env": { "UNICA_REQUIRE_HUMAN_CHOICE": "1" }
    }
  }
}
```

With a Node.js version supported by the Inspector, run
`npx @modelcontextprotocol/inspector@2.18.0 --web --config ./unica-confirmation.json`.
Connect to `unica-confirmation` and open **Connection Info**. Under
**Server Instructions**, check for `UNICA_REQUIRE_HUMAN_CHOICE is active`.
This setting makes the separate session refuse calls that require a
decision when the client cannot ask.

Run `unica.view` and verify `workspaceRoot` before using **Tools** to open
the original tool. **Edit as JSON** accepts its original tool arguments.
The Inspector shows the target and consequences in the confirmation form.

If the confirmation form displays **Choice** as a text field, switch that
form to **Edit as JSON**. Submit `{"choice":"confirm"}` only after deciding
to perform one of these four operations.

- `push` with `force:true`
- `infobase.restore` with `mode: replace`
- `push` deleting an installed extension
- `pull` with `force:true` that asks about local changes

For other questions, use the offered value. If it is unclear, choose
**Cancel** and open the recorded `elicitation/create` in **Protocol**.
The label and its `const` value are under
`requestedSchema.properties.choice.oneOf`. Start a fresh call and check
the question before using that value.


### Uninstalling

- **Codex** — run `codex plugin remove unica@unica`, then `codex plugin marketplace remove unica`.
- **Claude Code** — run `claude plugin uninstall unica@unica`, then `claude plugin marketplace remove unica`.
- **ZCode** — in **Settings → Plugins**, open the **…** menu for Unica and select **Uninstall**.
- **DeepSeek Harness** — in **Plugins → Installed**, select Unica and choose **Remove**.

Codex and Claude Code can reuse the cached runtime on a later installation.
The CLI commands above use the stable catalog name. For the candidate channel,
use `unica-next` as the catalog name and `unica@unica-next` as the plugin ID.

### A branch or an exact version

The marketplace is added by branch or by tag. A branch follows its channel:
`--ref main` (Claude Code: no suffix) serves the latest stable release,
`--ref next` (`#next`) the latest release of the
[candidate channel](#release-candidates), and updating the marketplace brings
the channel's next release. A tag pins one version: `--ref vX.Y.Z` (Claude
Code: `#vX.Y.Z`) installs exactly X.Y.Z and stays there. A candidate's tag
carries the `next` catalog, so its plugin is `unica@unica-next`:

```sh
codex plugin marketplace add IngvarConsulting/unica-marketplace --ref v0.13.0-rc.6
codex plugin add unica@unica-next
```

Tags `v0.9.1` through `v0.13.0-rc.5` carry the previous version's catalog and
install that previous version.
From `v0.13.0-rc.6` on, a tag installs its own version.

A marketplace with the same name (`unica` or `unica-next`) that is already
added by branch must be removed first, with
`codex plugin marketplace remove <unica|unica-next>` or
`claude plugin marketplace remove <unica|unica-next>` (the name in use), before
it is added by tag.

### ZCode

In **Plugin Marketplace → Add → Add Plugin Marketplace**, add the ZCode catalog URL
from the [installation guide](https://ingvarconsulting.github.io/unica/#zcode)
or the [candidate channel guide](https://ingvarconsulting.github.io/unica/next.html#zcode).
If you previously added the Claude catalog URL, add the ZCode URL for the same channel
to update the existing marketplace and keep the installed plugin. For a local
development build, add the root of the generated marketplace.
Install Unica from **Personal** and manage it in
**Settings → Plugins**. Keep only one Unica installation enabled. Refresh the
marketplace and update the whole plugin; do not replace just the runtime binary
or edit the installed cache.

Start a fresh task using the same model/provider and request `unica.run {}`.
It must return the current operation dictionary without starting 1C or requiring
unrelated arguments. An old task can retain the legacy `runtime.execute`
schema. A successful package build or direct MCP `tools/list` does not prove
that the model received the schema unchanged; the fresh-task trial is a separate
acceptance step. The reported optional-field discrepancy is tracked in
[#1032](https://github.com/IngvarConsulting/unica/issues/1032).

### DeepSeek Harness

In **Plugins → Experimental plugins**, enable **Custom plugin indexes**.
Open **Discover → Add index source** and paste the marketplace index URL shown in the [installation guide](https://ingvarconsulting.github.io/unica/index.html#dsh)
or the [next channel guide](https://ingvarconsulting.github.io/unica/next.html#dsh).
Select **Install** on the Unica card and enable the plugin.
For subsequent releases, refresh **Discover** and select **Update**.

Choose the workspace in DSH before asking the agent to use Unica. The bridge
sends the calling session's workspace with each tool request. Sessions sharing
a host can therefore work on different projects. To verify the selection, ask
the agent to read the workspace with `unica.view` and check the returned
`workspaceRoot`.

## Release candidates

Release candidates (`X.Y.Z-rc.N`) are served by a separate marketplace,
`unica-next`, from the `next` branch of the same repository; the stable
`unica` catalog never serves them. The channel always holds the newest
published version, so after the full release comes out, the update that
brought a candidate brings the release, and later candidates follow.

Keep only one of `unica@unica` and `unica@unica-next` installed: both start an
MCP server named `unica`. On a machine without the stable plugin, skip its
`remove` or `uninstall` line.

Codex:

```sh
codex plugin marketplace add IngvarConsulting/unica-marketplace --ref next
codex plugin remove unica@unica
codex plugin add unica@unica-next
```

Update the same way as the stable channel, with the channel's names:

```sh
codex plugin marketplace upgrade unica-next
codex plugin remove unica@unica-next
codex plugin add unica@unica-next
```

Claude Code:

```sh
claude plugin marketplace add IngvarConsulting/unica-marketplace#next
claude plugin uninstall unica@unica
claude plugin install unica@unica-next
```

Update with `claude plugin marketplace update unica-next` and
`claude plugin update unica@unica-next`, or turn on auto-update for
`unica-next` in `/plugin`: Claude Code leaves it off for third-party
marketplaces. The channel keeps its own runtime cache there, so its first start
downloads the core again.

To return to stable releases, swap the plugins back; the stable `unica`
marketplace from [Public installation](#public-installation) must still be
added. Until the full release is out, this returns to the previous stable
version.

```sh
codex plugin remove unica@unica-next
codex plugin add unica@unica
```

```sh
claude plugin uninstall unica@unica-next
claude plugin install unica@unica
```

## Legacy transition boundary

Unica `v0.7.8` is the immutable migration bridge. A local, duplicated, or
otherwise legacy installation must first run the published
[`install-unica.sh`](https://github.com/IngvarConsulting/unica/releases/download/v0.7.8/install-unica.sh)
or
[`install-unica.ps1`](https://github.com/IngvarConsulting/unica/releases/download/v0.7.8/install-unica.ps1).

Unica `v0.8.0` supports ordinary marketplace updates only from canonical
`v0.7.5`, canonical `v0.7.6`, canonical `v0.7.7`, canonical `v0.7.8`, and technical
`0.7.x` installations.
The version string alone does not make a local or duplicated installation
canonical.

Uninstall with:

```sh
codex plugin remove unica@unica
codex plugin marketplace remove unica
```

### Removed configuration keys

A key that Unica no longer knows makes its settings file refuse to load, and
the refusal names the key. Remove these keys when updating from an earlier
version:

| File | Key | What to do |
| --- | --- | --- |
| `unica.toml`, `unica.local.toml`, the file named by `UNICA_DOCUMENTATION_POLICY_FILE` | `[providers.kb-1ci]` | delete the section; the provider was removed |
| `unica.toml`, `unica.local.toml` | `search_rlm_timeout_seconds` in `[operational.code_intelligence]` | rename to `search_semantic_timeout_seconds` |
| `unica.toml`, `unica.local.toml` | `search_git_grep_timeout_seconds` in `[operational.code_intelligence]` | delete; literal search has no separate deadline |

## Data composition schemas

Read the template's datasets and settings with `unica.view`; every node
answer lists its operations in `can`. Read the chosen operation's contract at
its own address, for example `<DataSet address>.Query.Can.query.set`.
Preview with `unica.apply` and execute its `data.executionToken`, then read
the result and validate with `unica.check`. See the
[reports and printing reference](references/use-cases/reports-printing.md)
for grouping, parameters and the current boundary of schema creation. The XML format is
described in the [DataCompositionSchema specification](references/specs/1c-dcs-spec.md).

## Reading and changing source objects

Find logical addresses with `unica.search` using `corpus: "names"`.
Use `unica.resolve` when a physical path arrived from outside Unica.
Addresses have the form `<sourceSet>:<Kind>.<Name>...`; Unica resolves
physical source files internally.

Read a node with `unica.view` and validate it with `unica.check`, passing
its address in `at`. Results are returned in the MCP response. To change
an object, preview its operations with `unica.apply`, review the result,
and apply using the returned revision.

See [source-access](skills/source-access/SKILL.md) for navigation,
[code-patch](skills/code-patch/SKILL.md) for BSL changes, and
[xdto](skills/xdto/SKILL.md) for typed XDTO operations.

## Templates, embedded help and validation

Template registration and embedded help are `unica.apply` operations of the
owning object: `template.add`, `template.set`, `template.remove` and
`help.create`. Validation is `unica.check` over a node: the node kind
owns its validators (`cf`, `cfe`, `form`, `dcs`, `mxl`, `role`,
`subsystem`, `interface`, `meta`); the verdict travels in `data.status` and a
root outside the platform XML profile `2.20` is reported as a warning
diagnostic next to it. The retired `unica.template.*`, `unica.help.add` and
`unica.*.validate` names have no alias.

## Runtime delivery

The marketplace plugin contains skills, references, assets, `launch.sh`, and
three small native bootstrap binaries. It contains neither the `unica` core nor
engine binaries. Packaged `.mcp.json` invokes a command-scoped Git alias. Git's shell
runs `bootstrap/launch.sh`, which selects exactly one bootstrap:

- `darwin-arm64`;
- `linux-x64`;
- `win-x64` under Git for Windows.

The alias resolves the plugin root from whichever host it runs under. Claude
Code and ZCode rewrite `${CLAUDE_PLUGIN_ROOT}` before the shell sees it; Codex
leaves the token unset, and the shell falls back to Git's own `$PWD`/`$GIT_PREFIX`
pair. ZCode also publishes `ZCODE_PLUGIN_ROOT` as an alias. One launcher serves
all three hosts without a separate server or schema translator.

The bootstrap downloads only `unica-runtime-<target>.tar.gz` before MCP startup.
It reads the release-pinned `runtime-manifest.json`, verifies archive and file
SHA-256 values, publishes the core atomically in the host cache, and then execs
the single `unica` MCP process. Runtime stdout stays reserved for JSON-RPC;
bootstrap diagnostics use stderr.

The cache is `$CODEX_HOME/unica/runtimes` under Codex and
`${CLAUDE_PLUGIN_DATA}/runtimes` under Claude Code, which survives plugin
updates. Packaged `.mcp.json` passes the Claude token through
`UNICA_RUNTIME_CACHE_DIR`; a host that does not substitute it forwards the
literal token, and the bootstrap discards any value that still contains `${`
rather than creating a directory named after it. ZCode publishes
`ZCODE_PLUGIN_DATA` and the compatible `CLAUDE_PLUGIN_DATA` with the same value;
its runtime cache is below that plugin-data directory. The host façade also
recognizes `ZCODE_PLUGIN_DATA` without the compatible alias. Published data roots
precede `CODEX_HOME`; explicit `UNICA_RUNTIME_CACHE_DIR` and
`UNICA_PROVIDER_STATE_DIR` retain priority. Bootstrap-launched provider state
defaults to `<plugin-data>/unica/provider-state`. The local-debug package starts
the core directly instead: without `UNICA_PROVIDER_STATE_DIR`, the core uses
`~/.unica/provider-state`. Neither path is a workspace identity. No prior cache
is migrated or deleted.

The plugin-data directory is not a workspace identity. ZCode supplies
`ZCODE_PROJECT_DIR` and the compatible `CLAUDE_PROJECT_DIR`; conflicting project
paths are rejected. These variables are captured when the host starts the
server. When a client declares MCP `roots` in a session before protocol
2026-07-28, each workspace tool call without host request metadata asks for
them afresh, and the first root outranks the captured variables. A new session
project is therefore picked up without restarting the server. The existing canonical workspace/profile keys continue to
isolate project state.


If a host-required connection reports missing workspace context, the refusal
names the project variables, recognized request-metadata channel and the
client-roots status. `UNICA_HOST_CONTEXT_REQUIRED=1` (also used by packaged
launches) prevents the plugin's technical cwd from becoming a project.
Project variables are captured once: set `ZCODE_PROJECT_DIR` or the compatible
`CLAUDE_PROJECT_DIR` to an existing absolute project directory and reconnect
the MCP server from that project. A valid later request can recover the same
connection through recognized metadata, or client roots in a session that
supports them; the previous call's project is never remembered as fallback.
The recognized metadata channel is `codex/sandbox-state-meta` with `sandboxCwd`.
This is a channel contract, not a claim that every ZCode-compatible host sends
it. Unknown metadata keys are not used to guess the project. A captured startup
error remains unchanged until reconnect, but does not block valid per-call
context. A malformed context supplied for the current call still refuses
instead of choosing another project.

Each installed artifact lives below
`<artifact>/<version>--<asset-sha256>/<target>`. The SHA-256 component prevents
a rebuilt engine with the same upstream version from reusing or overwriting old
bytes. The generated `third-party/manifest.json` maps tools to those artifact
roots, and internal launches re-check the pinned binary hash.

The core download happens inside the host's MCP startup budget. Packaged
`.mcp.json` therefore declares `startup_timeout_sec`, which bounds this
pre-startup transfer. The host waits for the core to be verified and published
before it starts MCP; a host that does not know the key ignores it. ZCode 3.14.4
ignores this Codex startup key. Do not substitute a global tool-call timeout:
startup and operation budgets are distinct. Use the verified bootstrap
`prefetch` before a cold install when the host startup window is insufficient.

After startup, engine delivery is non-blocking for concurrent callers. The
first call that needs an absent engine starts one server-owned delivery from the
pinned `unica-toolchain` asset. Concurrent calls
share it. If the owner cannot finish inside the bounded wait window, the call
returns `work.status=working`; retry the same domain call after the suggested
interval. There is no public install tool, and cancelling one call does not
cancel the shared delivery. To populate the core and every engine before
building an offline image, run:

```sh
<plugin-root>/bootstrap/bin/<target>/unica-bootstrap prefetch --plugin-root <plugin-root>
```

Core and engine downloads and the network documentation providers share one
HTTP client. The operating system verifies certificates, so a corporate gateway
root installed in the OS trust store is accepted; on Linux `SSL_CERT_FILE` and
`SSL_CERT_DIR` replace the system bundle. When Linux yields no
certificates at all (for example, an image without `ca-certificates`, or an
unreadable `SSL_CERT_FILE`),
the chain is checked against bundled Mozilla roots instead; the two are never
mixed. HTTPS requests use `https_proxy` or
`HTTPS_PROXY`, then `all_proxy` or `ALL_PROXY`; only HTTP proxies are supported,
and `NO_PROXY` lists hosts reached directly (no CIDR ranges). These settings
are read when a Unica process starts; the background process is shared by all
sessions and exits after 15 minutes without work. If the OS does not trust the presented certificate, the refusal
names TLS interception by security software or a gateway as the likely cause.


## Shared daemon owner on Windows

The standard launcher keeps the normal process lifetime. To share one daemon
across Codex sessions with separate Windows process groups, explicitly run the
daemon owner from the installed release package.

1. Use a regular PowerShell session outside the MCP host. Set
   UNICA_PROVIDER_STATE_DIR and UNICA_RUNTIME_CACHE_DIR to the same absolute
   directories that your MCP host will use. Use a state directory dedicated to
   this installation.
2. Run the installed bootstrap in that session and leave it open until you are
   done. The owner prints Unica daemon owner ready when it accepts local
   connections. The first MCP request starts the daemon if needed.

   ~~~powershell
   & '<plugin root>\bootstrap\bin\win-x64\unica-bootstrap.exe' daemon-owner --plugin-root '<plugin root>'
   ~~~

3. Set UNICA_WINDOWS_DAEMON_OWNER to 1 in the MCP server environment. Restart
   any existing MCP sessions. Use the same release, runtime cache and provider
   state for every client in this mode. In Codex, pass the variables in the
   MCP server's explicit env configuration. Setting them in the owner terminal
   alone does not configure Codex. Use the command, arguments and working
   directory from the installed .mcp.json for the Git entry, or the installed
   bootstrap with run --plugin-root for the native entry.

The owner runs as your Windows user and accepts requests from the verified
runtime of that installation. The usual host process groups still govern MCP
frontends and their ordinary descendants. When the owner is unavailable, an
opted-in frontend can reuse a live matching daemon. A request that needs a new
daemon reports that the approved owner is unavailable.

To disable this mode, remove UNICA_WINDOWS_DAEMON_OWNER from the MCP
environment and restart those sessions. To stop or update the owner, close
the MCP clients, let their daemon finish its work and exit on idle, then
press Ctrl+C in the owner terminal. The daemon removes its connection
record when it exits normally. For an upgrade, start the owner using the
newly installed bootstrap and reconnect the clients to that installation.

## Skills

The `skills/` tree covers configuration and extension metadata, forms, roles,
DCS/MXL, command interfaces, EPF/ERF and BSP registration, database/build
workflows, BSL search and diagnostics, integrations, background jobs,
performance, security, data separation, release support, autonomous runtime,
platform help, and logical source-resource inspection with a guarded BSL
replacement fallback.

It also covers applied-solution design, where the question is what to build
rather than how to write it: choosing the object class and typing its attributes
(`metadata-modeling`), designing registers (`register-design`), what a document
records and under which locks (`document-posting`), which event handler owns a
piece of logic (`object-events`), the managed form module and its client/server
boundary (`form-events`), which module hosts a procedure
(`module-placement`), the transaction, lock and responsible-read rules the
others defer to (`transactions-locks`), and concurrent editing of one object by
several users (`object-locks`).

## Local development

The source tree intentionally contains no generated tool binaries. Source
`.mcp.json` starts `cargo run --manifest-path ../../Cargo.toml --bin unica`.
Build a current-host development package under the distinct `unica-dev`
marketplace with:

```sh
scripts/dev/install-local-unica.sh
```

On native Windows x64, run the script from **Git Bash** included with 64-bit Git
for Windows. The local build requires Python 3.12 or newer, Rust of the version
pinned in `rust-toolchain.toml` with the native MSVC toolchain, Microsoft C++ Build Tools, and the Windows SDK. A current
Codex CLI is required for the install and fresh-prompt verification steps.

WSL keeps Linux semantics and builds `linux-x64`. MSYS2 and Cygwin are not
supported shells for this installer; use Git Bash.

Useful flags:

```sh
scripts/dev/install-local-unica.sh --skip-build
scripts/dev/install-local-unica.sh --skip-install
scripts/dev/install-local-unica.sh --marketplace-name unica-dev
```

Claude Code loads a plugin directory directly, so the source tree needs no
marketplace and no install step:

```sh
claude --plugin-dir ./plugins/unica
```

To package a current-host Claude debug build instead, pass
`--local-debug-host claude` to `scripts/ci/package-unica-plugin.py`.

For ZCode, use `--local-debug-host zcode`, an explicit
`--local-debug-target`, and a separate `--marketplace-name unica-zcode-dev`.
The packager writes a root `marketplace.json` with a relative plugin source
and an absolute-root binary launcher. Add the generated `marketplace/`
directory in the Desktop marketplace UI; do not install the source checkout's
Cargo launcher as the local binary package. Registration, installation and
fresh-task acceptance are manual steps. No global ZCode CLI is required.

## Internal error reports

Versions containing the error reporter send internal Unica failures to
`https://glitch.ingvar.pro` (Ingvar Consulting's GlitchTip). Reporting is on by
default. It covers Rust panics and explicitly classified internal failures;
ordinary operation refusals and diagnostics in your BSL code are not reports.

Reports contain the Unica version, operating system/architecture, a fixed failure
category and cleaned frames from Unica's own code. They exclude panic/error text,
source contents, project paths and object names, MCP arguments, 1C data, user or
computer names, logs, breadcrumbs and persistent installation identifiers. The
receiving server necessarily sees technical connection information, including
the network IP address. Performance, session and usage tracking are disabled.

To disable reporting, set `UNICA_ERROR_REPORTING=0` in the environment of the
application that starts Unica, for example:

```sh
UNICA_ERROR_REPORTING=0 codex
UNICA_ERROR_REPORTING=0 claude
```

For a desktop host, configure its process environment before starting it. Close
all Unica sessions and stop remaining Unica processes before restarting the host:
an existing shared daemon retains its old environment. The setting is inherited
by newly launched child processes. Disabled reporting makes no reporting network
requests. A full queue or unavailable receiver drops reports; it never prevents
working locally. Reports are not queued on disk.

The public data policy is available in [Russian](https://ingvar.pro/products/unica/privacy)
and [English](https://ingvar.pro/products/unica/privacy/en).

## Release pipeline

The source workflow builds the core and `unica-bootstrap` natively on each
runner, creates three deterministic core archives and checksum metadata,
re-downloads published core bytes, checks every pinned engine address, proves a
full `prefetch`, and emits one thin marketplace payload carrying both host
catalogs. Engine bytes remain in immutable `unica-toolchain` releases. A
separate workflow opens a plugin-only
staging PR in `IngvarConsulting/unica-marketplace`. After that commit is tagged
immutably, a catalog-only promotion PR points both stable `git-subdir` entries,
`.agents/plugins/marketplace.json` for Codex and `.claude-plugin/marketplace.json`
for Claude Code, to the tag.

The public catalog is never promoted before the source assets, staging commit,
and immutable marketplace tag exist.

## Verification

```sh
python3.12 -m pip install -r tests/ci/requirements.txt
python3.12 -m unittest discover -s tests/ci
python3.12 -m py_compile scripts/ci/*.py tests/ci/*.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace -- --test-threads=1
git diff --check
```

[Авторы, источники и лицензии](ATTRIBUTIONS.md).
License: LGPL-3.0-or-later.
