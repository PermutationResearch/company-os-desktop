# Company OS Desktop management plane — implementation contract

Status: draft 2026-09-16 (preview, not release-supported)

This is the single authoritative contract for the desktop management plane: installer, signed
updates, doctor/repair, harness adapters, telemetry, device policy, signed remote commands, the
first-run and health UI, and the loopback RPC auth that gates all of it. It merges three lens
designs (security / operator-UX / minimal-diff) under the judges' instructions: the minimal-diff
skeleton wins; the security floor from lens 1 replaces its trust decisions; the operator surface
from lens 2 is grafted on. Every fleet, policy, remote-command and telemetry-to-company claim is
PREVIEW under ADR 0002. Nothing here is release-supported until the `customer_desktop_release` gate
in `config/company-os-maturity-gates.v1.json` passes.

Ground truth this document must not contradict is in §1. Server-side routes this document needs
but does not own are listed in §14 as PROPOSED; the fork ships against fixtures and a mock server
until they exist.

---

## 1. Ground truth, non-goals, naming

### 1.1 Fixed identifiers (ADR 0004; hardcoded in `apps/zeron/src/daemon.rs:15,18` and `crates/update/src/lib.rs::restart_service`)

| Thing | Value |
| --- | --- |
| Binary | `company-os-desktop` (built from `apps/zeron`, one `[[bin]]`) |
| CLI alias | `zeron` = symlink to the same binary; clap `bin_name` from `argv[0]` basename; no second binary |
| Bundle | `~/Applications/Company OS.app`, bundle id `com.hsmii.companyos.desktop` |
| launchd label | `com.hsmii.companyos.desktop` (`~/Library/LaunchAgents/com.hsmii.companyos.desktop.plist`) |
| systemd unit | `company-os-desktop.service` (`$XDG_CONFIG_HOME/systemd/user/`) |
| Data dir (device_root) | `~/.company-os-desktop` (`COMPANY_OS_DESKTOP_DATA_DIR`, legacy `ZERON_DATA_DIR`) |
| Managed layout | `~/.company-os-desktop/app/<ver>/company-os-desktop` + `app/current` symlink |
| Artifacts | `company-os-desktop-<ver>-<os>-<arch>.tar.gz`, `…-macos-<arch>-app.tar.gz` |
| Env prefix | `COMPANY_OS_DESKTOP_*`; `ZERON_*` are read-only legacy fallbacks; no new `ZERON_` names |
| Company OS API | `http://127.0.0.1:3847` (`HSM_COMPANY_API_BASE`/`HSM_CONSOLE_URL`), health `GET /api/company/health` |
| IPC | WebSocket `127.0.0.1:27654` (`ZERON_IPC_PORT`, no `COMPANY_OS_DESKTOP_*` twin) |
| Internal crates | stay `zeron-*` (engine/rpc/ui/sync/update/harness); not product names |

### 1.2 Non-goals and boundaries

- The server stack (hsm_console + Postgres) is installed only by the separately published Docker
  installer: `curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash`.
  The desktop installer never runs it; it prints it. The fork launcher (commit 237597c,
  `apps/zeron/src/main.rs::fetch_company_os_installer`) already downloads it into
  `~/.company-os-desktop/installer/install.sh` and attaches to a running API. Local-first means the
  server runs on the same machine in Docker; SQLite/local-storage profiles were rejected.
- The untracked parent scaffold (`crates/companyos-device/`, `native/companyos_desktop/`,
  `packaging/`, `scripts/companyos-device-contract.test.mjs`, `scripts/package-companyos-bundle.sh`,
  `docs/companyos-device/`) belongs to a Codex session. Ignore it: never build on it, never delete it.
- Windows is net-new everywhere and is scoped to Phase 4 (§13). `install/install.ps1` exists only so
  the documented URL never 404s; it exits 19 and runs nothing.
- `dist/` is unreadable under a global Read deny. All new installer assets live under a new
  fork-root `install/` directory. `dist/` is not modified.
- Telemetry uses the parent's `hsm.telemetry.v1` schema only (`src/telemetry.rs`,
  `src/company_os/fleet_telemetry.rs`, migration 20260917020000). New event names and fields are
  appended to `docs/company-os/TELEMETRY.md` in the same commit. No second schema.
- The loopback RPC gains local auth (§9.1) before any management method registers.
- Shared working tree: `apps/zeron/src/main.rs` carries another session's uncommitted hunks. Stage
  own hunks only; run `node scripts/shared-tree-doctor.mjs --attribute` before leaving an edit.

### 1.3 Trust decisions (fixed)

1. Release trust = Ed25519 keys compiled into the binary (`crates/update/src/signing.rs`) and
   embedded verbatim in `install/install.sh`. Keys are never delivered over the manifest channel; no
   `next_key`, no `latest.txt`, no skip flag.
2. macOS pre-execution gate = `codesign --verify --deep --strict` + pinned Team ID, then the
   Apple-verified binary runs `verify-release`. Linux pre-execution gate = `openssl pkeyutl -rawin`
   raw Ed25519 (OpenSSL ≥ 1.1.1). No minisign, no cross-fallback between formats.
3. Company control trust = a dedicated control-signing public key pinned at enrollment. Device
   commands and device policy are verified with ed25519-dalek under that key. The run-capability
   verifying key in `~/.hsmii` is interim key material only (§10.3) and is never re-read at runtime.
4. Enrollment authority stays shell+DB (`daemon_auth.rs:196-211`): tokens/credentials are minted
   by a server-host bin; the only HTTP route exchanges an already-authorized single-use token.
5. Secrets cross only into a child's environment at spawn (`SecretBroker::inject`) or into a
   closure (`with_secret`); never RPC, ACP frames, argv, transcripts, `adapter.json`, telemetry.
6. Policy is narrow-only and composes through the server's `resolve_effective_guardrails`; the
   desktop mirrors the intersection, the server's run grant stays authoritative.
7. Telemetry: every event is a `Serialize` struct; a byte-level redaction gate drops events; policy
   caps telemetry and never forces it on.

---

## 2. Layout on disk (`device_root = ~/.company-os-desktop`, dirs 0700, files 0600 unless noted)

```
app/<ver>/company-os-desktop      0755   Managed install (Linux); macOS uses ~/Applications/Company OS.app
app/current -> <ver>                     temp symlink + rename
install.json                             {schema:"company-os-desktop.install.v1", version, channel, method:
                                          curl|dmg|deb|airgap|mdm, install_kind: managed|mac_app|unmanaged,
                                          installed_at, installer_sha256, signed:true, release_key_id}
policy/local.json                        narrow-only local knobs (§10.2)
policy/current.json + current.sig        server-signed device policy (Phase 3) — raw bytes as served
policy/current.seal                      HMAC-SHA256(device_seal_key, current.json) — seal key in SecretBroker
updates/<ver>/…                          staged updates (existing)
updates/seen-log-head                    sha256 of the last verified release-log line (anti-rollback)
updates/update-log.jsonl                 every verified manifest {at, version, channel, key_id, manifest_sha256}
enrollment.json                          {schema:"company_os.device_enrollment.v1", company_id, company_display_name,
                                          api_base, device_id, agent_ref:"company-os-desktop", credential_id,
                                          credential_expires_at, control_key_id, device_public_key, enrolled_at}
secrets/<account>                        ProtectedFile backend (Linux default; macOS Keychain preferred)
telemetry/state.json                     {install_id, mode, level, local_override, sink, killed_at, counters…}
telemetry/queue/<epoch_ms>-<seq>.jsonl   one envelope per line, 1 MiB segments; queue/cursor.json
audit/commands.jsonl  audit/repairs.jsonl  audit/nonces.jsonl   append-only, temp+rename
adapters/<slug>/adapter.json             custom adapters (§7.5)
rpc-token                                32 random bytes hex, rotated per engine start (§9.1)
device-id  engine.lock  harness-prefs.json  session.json  logs/  daemon.log  installer/install.sh   (existing)
```

Per-device state lives under `device_root` like `harness-prefs.json` (never under profile
`store_root`). Every writer uses the temp+rename pattern from `crates/engine/src/registry.rs::persist_prefs`.

---

## 3. Installer — `install/install.sh`

`install/install.sh` (POSIX `sh`) is the canonical source. `edge/src/install.sh` is a byte-identical
copy (`scripts/sync-installer.sh` copies; `scripts/installer-sync-contract.test.sh` asserts `cmp`).
The Cloudflare Worker keeps `import installSh from "./install.sh"` (`edge/src/index.ts:46,122`).

### 3.1 Invocation and flags

```
curl -fsSL https://<edge>/install.sh | sh -s -- [flags]

--org <company-uuid>            enroll after install (requires one credential source below)
--credential-file <path>        0600 enrollment bundle (§10.3) — works today
--token-stdin | --token-file <p>  short-lived enrollment token (Phase 3, PROPOSED exchange route)
--token <t>                     accepted but prints: "warning: --token is visible in shell history and ps; prefer --token-stdin"
--api-base <url>                default http://127.0.0.1:3847
--channel stable|beta           default stable; org pin only ever comes from policy
--version <v>                   explicit version (downgrade allowed only with --version)
--from-bundle <dir>             airgap: BASE=file://<dir>, identical verification, no network
--no-daemon  --no-enroll  --replace-zeron  --reinstall  --dry-run  --json
--uninstall [--purge]           delegates to install/uninstall.sh
Env: COMPANY_OS_DESKTOP_BASE_URL (release base, default https://desktop.hsm-ii.com PROPOSED host),
     COMPANY_OS_DESKTOP_DATA_DIR, COMPANY_OS_DESKTOP_TEAM_ID (test override only; never read in release builds)
```

There is no `--insecure-skip-signature` and no skip-verify flag of any spelling; the contract test
rejects `--insecure`, `skip-verif`, `--no-verify`.

### 3.2 Steps (each prints `[n/9] <label>`; nothing downloaded executes before step 4 passes)

1. **preflight** — `uname -s/-m` ∈ {Darwin arm64|x86_64, Linux x86_64|aarch64} else exit 10; Windows
   (MSYS/MINGW/CYGWIN) exit 19; `curl`, `tar`, `sha256sum|shasum` present; `$HOME` writable; ≥ 600 MiB
   free at data dir (exit 14); `flock ~/.company-os-desktop/install.lock` (busy → exit 21);
   `~/.local/bin/zeron` exists and is not a symlink into `~/.company-os-desktop/app/current` → exit 18
   unless `--replace-zeron` (moves it to `zeron.upstream.bak`); an upstream `zeron.service`/`~/.zeron`
   is never touched (doctor reports it).
2. **resolve** — `GET $BASE/releases/<channel>/manifest.json` + `manifest.json.sig` +
   `$BASE/releases/release-log.jsonl` (curl `--proto =https --tlsv1.2`; `file://` in airgap);
   `--version v` → `releases/manifests/<v>.json` (+ `.sig`). `/releases/manifest.json` stays the
   stable alias during the one-release overlap (§4.5). `latest.txt` is never consulted.
3. **verify manifest** —
   - Linux: `openssl pkeyutl -verify -pubin -inkey <pinned.pem> -rawin -in manifest.json -sigfile manifest.json.sig`
     against each pinned key (`RELEASE_PUBKEYS_B64="<key_id_a>:<b64> <key_id_b>:<b64>"`, PEM built
     from the raw 32 bytes in-script). No usable `openssl` → exit 13
     `repair: sudo apt-get install -y openssl   # OpenSSL >= 1.1.1 is required to verify releases`.
   - macOS: the shell verifier is optional (used when `openssl` supports `-rawin`, e.g. brew
     `openssl@3`); the mandatory gate is step 6.
   - Manifest must carry `schema == "company-os-desktop.release-manifest.v2"`, `channel` == requested,
     unexpired `expires_at`, `key_id` ∈ pinned set, and its `version` must appear in
     `release-log.jsonl` whose chain verifies and whose head ≥ `updates/seen-log-head` (anti-rollback,
     exit 13 `release older than the last verified release; refusing rollback`).
4. **download + checksum** — artifact from `files[<name>]`; `sha256` and `size` must match, else exit
   12 and the `.partial` is removed. Exit 11 on network failure.
5. **stage** — extract into `mktemp -d` on the same filesystem as the target.
6. **platform gate (macOS only)** — `codesign --verify --deep --strict` and
   `codesign -dv --verbose=4` TeamIdentifier == `PINNED_TEAM_ID`, `spctl --assess --type execute`
   (notarization). Failure → exit 13 `repair: download the notarized dmg from the release page`. Only
   then the extracted binary runs `company-os-desktop verify-release --manifest … --sig …` (compiled-in
   keys; exit 13 on failure). On Linux this step runs `verify-release` too (belt and braces).
7. **layout + links** — Linux: `app/<ver>/`, `app/current` (temp symlink + rename),
   `~/.local/bin/company-os-desktop` and `~/.local/bin/zeron` → `app/current/company-os-desktop`,
   `~/.local/share/applications/company-os-desktop.desktop` from `install/linux/`. macOS:
   `~/Applications/Company OS.app` (`InstallKind::MacApp`), both symlinks into
   `Contents/MacOS/company-os-desktop`. Then `install.json`, `policy/local.json` `{update:{channel}}`.
   Cross-check: `"$BIN" doctor --json | .checks[] | select(.id=="install").detail.release_key_id`
   must equal the script's key id, else exit 20 and the staged dir is removed.
8. **daemon** — `"$BIN" daemon install` (daemon.rs is the only unit writer; the script contains no
   unit text). Skipped with `--no-daemon`. Self-heal = existing `KeepAlive.SuccessfulExit=false` /
   `Restart=on-failure`; `loginctl enable-linger` as today. Failure → exit 16.
9. **enroll + server + card** — with `--org`: `"$BIN" enroll --org … (--credential-file|--token-stdin|--token-file)`
   then `daemon restart`; failure → exit 17, install kept. Then probe
   `http://127.0.0.1:3847/api/company/health`; not 200 → the card prints the server installer
   one-liner (never run). Then `"$BIN" doctor --json`; `install|daemon|engine` must be `ok|warn`.

### 3.3 Exit codes (every non-zero exit ends with `repair: <exact command>`)

| Code | Meaning | Default repair line |
| --- | --- | --- |
| 0 | ok | — |
| 2 | usage | `sh install.sh --help` |
| 10 | unsupported platform | `see docs/device-plane/INSTALL.md#platforms` |
| 11 | network/download | `re-run; or use --from-bundle <dir>` |
| 12 | checksum/size mismatch | `re-run (partial removed)` |
| 13 | signature invalid, manifest expired, rollback, or no verifier | `sudo apt-get install -y openssl` / `download the notarized dmg` |
| 14 | insufficient disk | `zeron doctor --fix` (prunes staged updates) |
| 15 | permissions | `chmod 0700 ~/.company-os-desktop` |
| 16 | daemon install failed | `zeron daemon install` |
| 17 | enrollment failed (install kept) | `zeron enroll --org <id> --credential-file <path>` |
| 18 | foreign `~/.local/bin/zeron` | `… --replace-zeron` |
| 19 | Windows deferred | `see docs/device-plane/WINDOWS.md` |
| 20 | script key ≠ compiled key | `re-download install.sh from the release page` |
| 21 | install lock busy | `wait; or rm ~/.company-os-desktop/install.lock if no installer runs` |
| 22 | already enrolled with another company | `zeron unenroll` |

`--json` prints exactly `{"ok":false,"step":<n>,"code":<code>,"repair":"<line>"}` on failure and
`{"ok":true,"card":{…}}` (same fields as the card) on success.

### 3.4 Success card (exactly 6 lines)

```
✓ Company OS Desktop 0.3.0 installed   channel stable · signed ok (key a1b2c3d4) · 41s
  App      ~/Applications/Company OS.app       CLI  zeron  (company-os-desktop)
  Daemon   running  com.hsmii.companyos.desktop   logs ~/.company-os-desktop/daemon.log
  Company  Managed by Acme · device 3f9a…c1     (or: local-personal · not enrolled)
  Server   attached http://127.0.0.1:3847      (or: not found → curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash)
  Next     open -a "Company OS"    ·    zeron doctor
```

### 3.5 Idempotency

Same version → "already installed — relinking", unit rewritten only if bytes differ, daemon restarted
only when the binary digest changed and the engine is quiescent (`daemon install --if-changed` asks
the running engine over RPC; busy → "restart deferred"). Newer → stage, flip, `daemon restart`.
Older → refuse unless `--version` explicit. Re-runs never touch `device-id`, `profiles/`, `secrets/`,
`harness-prefs.json`, `enrollment.json`, `policy/`, `telemetry/`, `adapters/`. `--org` on a device
enrolled with another company → exit 22.

### 3.6 Uninstall — `install/uninstall.sh` ≡ `company-os-desktop uninstall [--purge] [--yes]`

Stops and removes unit/plist, `app/`, both symlinks, `.desktop`, `rpc-token`, `install.json`,
`policy/`, and ALWAYS the device credential, device keypair and `enrollment.json` (best-effort
`deregister`). Keeps `profiles/`, `device-id`, `secrets/` (provider logins) unless `--purge`, which
also removes the data dir, Keychain items `com.hsmii.companyos.desktop.*`, and the telemetry queue.
Never touches `~/.hsmii` or the Docker stack; prints the server installer's `--uninstall` command.

### 3.7 Airgap — `install/airgap-bundle.sh --version <v> --platform <os-arch>…`

Produces `company-os-desktop-<v>-airgap.tar` = `install.sh`, artifact(s), `manifest.json`,
`manifest.json.sig`, `release-log.jsonl`, `SHA256SUMS` (+`.sig`), `sbom.cdx.json`, `keys/*.pub`.
`--from-bundle` sets `BASE=file://…`, same verification, zero network; enrollment deferred
(`doctor` reports `enrollment: pending`).

### 3.8 MDM

- `install/mdm/jamf-install.sh`: root installs to `/Applications/Company OS.app` (`--system`), then
  `sudo -u "$console_user" -H sh install.sh --no-enroll …`. `daemon install` is deferred to first
  login (a LaunchAgent bootstrap script), because `launchctl bootstrap gui/<uid>` fails with no user
  session. Enrollment token (Phase 3) arrives as a Jamf encrypted parameter piped to `--token-stdin`;
  never argv; never a long-lived credential file through MDM.
- `install/mdm/com.hsmii.companyos.desktop.mobileconfig`: managed prefs domain
  `com.hsmii.companyos.desktop` = `{OrgId, ApiBase, UpdateChannel, ManagedBy}` (hints only, read via
  CFPreferences before env) + PPPC (Accessibility, ScreenCapture) + notifications. No token, no policy.
- `install/mdm/intune-install.ps1`: Phase 4 stub.

---

## 4. Release signing and the update crate (`crates/update`)

### 4.1 Manifest v2 (`releases/<channel>/manifest.json`, signed bytes served verbatim)

```json
{"schema":"company-os-desktop.release-manifest.v2","version":"0.3.0","channel":"stable",
 "published_at":"2026-09-16T20:00:00Z","expires_at":"2026-10-16T20:00:00Z",
 "required_version_min":"0.2.4","key_id":"a1b2c3d4",
 "files":{"company-os-desktop-0.3.0-linux-x86_64.tar.gz":{"sha256":"…","size":48211234},
          "company-os-desktop-0.3.0-macos-arm64-app.tar.gz":{"sha256":"…","size":61233120}}}
```

`manifest.json.sig` = base64 raw Ed25519 signature over the exact manifest bytes. `expires_at` ≤
`published_at + 30 d`; a scheduled `release.yml` job (`refresh-manifests`, weekly) re-signs the
current manifests so a frozen edge cannot serve an old-but-valid manifest forever.

### 4.2 Release log (`releases/release-log.jsonl`, append-only)

Line: `{"seq":41,"version":"0.3.0","channel":"stable","manifest_sha256":"…","prev":"<sha256 of the previous line>","published_at":"…","sig":"<b64 ed25519 over the line sans sig>"}`.
Clients verify every line's signature and the `prev` chain, then persist the head hash to
`updates/seen-log-head`. A manifest whose version is absent from the log, or a head older than the
stored head, is refused (`refuses_rollback`).

### 4.3 Rust surface

```rust
// crates/update/src/signing.rs
pub struct PinnedKey { pub key_id: &'static str, pub public_key: [u8; 32] }
pub const PINNED_RELEASE_KEYS: &[PinnedKey] = &[ /* cos-release-2026a, cos-release-2026b */ ];
pub const PINNED_TEAM_ID: &str = "<TEAMID>";
pub fn key_id(public_key: &[u8; 32]) -> String;              // first 8 hex of sha256(raw pubkey)
pub fn verify_manifest(bytes: &[u8], sig_b64: &str) -> Result<VerifiedManifest, SigningError>;
pub enum SigningError { UnknownKeyId(String), BadSignature, Expired { expires_at: String }, Malformed(String) }

// crates/update/src/release_log.rs
pub struct ReleaseLog { pub head: String, pub entries: Vec<ReleaseLogLine> }
pub fn parse_and_verify(bytes: &[u8]) -> Result<ReleaseLog, SigningError>;
pub fn load_seen_head(data_dir: &Path) -> Option<String>;
pub fn store_seen_head(data_dir: &Path, head: &str) -> anyhow::Result<()>;   // temp+rename
pub fn check_not_rollback(log: &ReleaseLog, seen_head: Option<&str>, version: &str) -> Result<(), SigningError>;

// crates/update/src/lib.rs (additions; v1 fields keep serde(default) for the overlap release)
pub struct Manifest { pub schema: String, pub version: String, pub channel: String, pub published_at: String,
    pub expires_at: String, pub required_version_min: Option<String>, pub key_id: String,
    pub files: BTreeMap<String, FileMeta> }
pub struct FileMeta { pub sha256: Option<String>, pub size: Option<u64> }
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdatePolicy { pub channel: UpdateChannel /* Stable|Beta|Manual */, pub pinned_version: Option<String>,
    pub required_version_min: Option<String>, pub auto_apply: bool }
pub async fn fetch_manifest(edge_url: &str, policy: &UpdatePolicy) -> anyhow::Result<VerifiedManifest>; // replaces fetch_latest
impl Updater { pub fn spawn(edge_url: String, quiescent: Option<QuiescentCheck>, policy: tokio::sync::watch::Receiver<UpdatePolicy>) -> Self; }
pub struct UpdateStatus { /* existing */ pub channel: String, pub pinned_version: Option<String>,
    pub signature_ok: bool, pub key_id: Option<String>, pub policy_blocks_apply: Option<String> }
```

`download_release_file` keeps its sha256 check and now also enforces `size`. `pinned_version`
stops staging any other version; `required_version_min` forces apply of an install older than it
(quiescence still gates); a pin absent from the release log resolves to `policy_blocks_apply =
"pinned version not in release log"`, never a silent no-op. `Cargo.toml`: add `ed25519-dalek`
(already in `Cargo.lock`), `base64`, `sha2` (present).

### 4.4 `company-os-desktop verify-release --manifest <p> --sig <p> [--release-log <p>]`

Exit 0 on success; exit 13 with `verify: <SigningError>` otherwise. Used by the installer, the
airgap bundle and CI.

### 4.5 Producer and overlap (Phase 0 ships the producer first)

`scripts/sign-release.sh <channel> <version>` (CI only; key in `COMPANY_OS_RELEASE_SIGNING_KEY`
secret, never in the repo) writes `manifest.json.sig`, `SHA256SUMS(+.sig)`, appends the release-log
line, and uploads `releases/<channel>/manifest.json(.sig)`, `releases/manifests/<v>.json(.sig)`,
`releases/release-log.jsonl`. `release.yml` calls it after the existing manifest build
(`.github/workflows/release.yml:148-162`), keeps `latest.txt` for one release (N), and removes it in
N+1 when `crates/update` starts refusing unsigned metadata. `edge/src/index.ts:139-148`: `mutable`
gains `key.endsWith(".sig") || key.endsWith(".jsonl")` (max-age=60). Rotation = a release whose
binary carries both key ids for 90 days; the manifest carries `key_id` only.

**N+1 is now (desktop).** `crates/update` refuses unsigned metadata: `ACCEPT_UNSIGNED_V1_MANIFEST`
is `false`, an unverified manifest never sets `apply` or `forced`, an artifact without `sha256` is
never downloaded, and the edge feed must be HTTPS (`validate_release_feed`; loopback HTTP only in
debug builds and the crate's own tests). A shipped release binary pins **no** key until the
CI-custody key replaces slot 1: the development key `789aeac8` is trusted by debug and test builds
only, so a release build without the custody key fails closed instead of trusting it.

---

## 5. Daemon (`apps/zeron/src/daemon.rs`)

- `CAPTURED_ENV` gains `COMPANY_OS_DESKTOP_EDGE_URL`, `COMPANY_OS_DESKTOP_CHANNEL`,
  `COMPANY_OS_DESKTOP_MANAGEMENT` and DROPS `ZERON_EDGE_TOKEN` (daemon.rs:36 — a bearer at rest in a
  plist). Every other existing name stays (`ZERON_IPC_PORT`, `COMPANY_OS_ACP_EXECUTABLE`, `HSM_ACP_*`
  have no twins). The engine reads `ZERON_EDGE_TOKEN` from `~/.company-os-desktop/env` (0600,
  `EnvironmentFile=` already sourced) when a dev edge needs it.
- `install()` becomes idempotent: render, byte-compare with the existing unit/plist, skip bootstrap
  when identical and `status()` is running; `--if-changed` restarts only under the quiescent gate.
- `pub fn state() -> DaemonState { Running{pid}, Loaded, Stopped, NotInstalled, Unsupported }` for doctor.
- `uninstall(purge: bool)`.
- The false comment at daemon.rs:16-17 is corrected; the `include_str!` moves to
  `../../../install/install.sh`; test `curl_installer_uses_fork_names` asserts the script calls
  `daemon install`, mentions `~/.company-os-desktop/app`, `company-os-desktop.service` only via the
  binary, and contains no `[Unit]`, `ExecStart=`, `zeron.service`, `~/.zeron`, `latest.txt`.

---

## 6. Doctor and repair

Checks live in the leaf crate `crates/device` (`company-os-device`) so `company-os-desktop doctor`
runs without assembling an engine or taking `InstanceLock`. Types live in `crates/rpc/src/device.rs`
beside `desktop_control.rs` (`pub mod device; pub use device::*;`).

### 6.1 Types

```rust
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(rename_all = "camelCase")]
pub struct DoctorReport { pub schema: String /* "company_os.desktop_doctor.v1" */, pub generated_at: String,
    pub desktop_version: String, pub device_id: String, pub install_kind: String /* managed|mac_app|unmanaged */,
    pub overall: DoctorStatus, pub doctor_hash: String /* sha256[:16] of checks[*].{id,status} */,
    pub checks: Vec<DoctorCheck> }
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)] #[serde(rename_all = "snake_case")]
pub enum DoctorStatus { Ok, Warn, Fail, Skipped }
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(rename_all = "camelCase")]
pub struct DoctorCheck { pub id: String, pub label: String, pub status: DoctorStatus,
    pub summary: String /* ≤120 chars */, pub detail: serde_json::Value /* ids/bools/classes only, ≤512 bytes */,
    pub fix: Option<DoctorFix>, pub applied: Option<FixOutcome> }
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(rename_all = "camelCase")]
pub struct DoctorFix { pub action: String, pub command: String /* copy-paste CLI */, pub automatic: bool }
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(rename_all = "snake_case")]
pub enum FixOutcome { Fixed, Deferred { reason: String }, Failed { error_class: String } }
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)] #[serde(rename_all = "snake_case")]
pub enum HealthFacet { Ok, Attention, Stale, Off }
#[derive(Serialize, Deserialize, Clone, Debug)] #[serde(rename_all = "camelCase")]
pub struct DeviceHealth { pub engine: HealthFacet, pub policy: HealthFacet, pub telemetry: HealthFacet,
    pub update: HealthFacet, pub doctor_hash: String }

// crates/device/src/doctor.rs
pub struct Probes { /* injected: fs, daemon status, tcp dial, keychain presence, http HEAD */ }
pub async fn run(paths: &DevicePaths, probes: &dyn Probes, fix: bool) -> DoctorReport;
```

`detail` never contains an unhashed `$HOME` path, a token, an account id, or free log text.

### 6.2 Ordered checks (ids are API)

| # | id | probe | fix.action (automatic) |
| --- | --- | --- | --- |
| 1 | `install` | binary under `app/current`/bundle; `install.json`; `release_key_id` == compiled key; `--verify-install` re-hashes against `update-log.jsonl` | `install.reinstall` → `curl … install.sh \| sh -s -- --reinstall` (manual) |
| 2 | `binary_integrity` | macOS `codesign --verify --strict`; Linux mode 0755, not world-writable | manual |
| 3 | `daemon` | `daemon::state()`; unit bytes == rendered | `daemon.reinstall` (auto), `daemon.start` (auto) |
| 4 | `engine` | dial `127.0.0.1:{ipc}` `EngineReady` with the rpc token within 1500 ms; `engine.lock` holder alive | `lock.remove_stale` (auto, only when holder pid is dead), `daemon.restart` (auto, quiescence-gated) |
| 5 | `rpc_auth` | `rpc-token` present, 0600, owner uid | `rpc.rotate_token` (auto; asks the engine over RPC) |
| 6 | `ui` | headed log age/crash marker; macOS bundle; Linux `.desktop` + `zeron://` handler registered | `links.relink` (auto) |
| 7 | `disk` | free bytes at data dir: < 2 GiB warn, < 500 MiB fail | `updates.prune` (auto: staged `updates/*`, `app/<v>` except current+previous) |
| 8 | `permissions` | data dir 0700, `secrets/` 0700, secrets 0600, nothing world-writable in `app/`; macOS PPPC when computer control is on | `fs.chmod` (auto); PPPC → `zeron computer-control-permissions` (manual) |
| 9 | `harness_binaries` | per enabled adapter `detect_local_install()` (fs probe via `zeron_harness::acp::probe_installed`); `company-os-provider-broker` basename resolvable | manual: the adapter's `install_or_instruct()` hint |
| 10 | `model_credentials` | per provider `credential_present() -> bool` only (Keychain probe bounded 15 s as in `agent_accounts.rs`) | manual `zeron login --harness <id>` |
| 11 | `enrollment` | `enrollment.json` present, credential present in SecretBroker, unexpired, device key readable; `pending` on airgap | manual `zeron enroll …` |
| 12 | `policy_sync` | cache present, seal ok, signature ok (Phase 3) or `signed:false` (Phase 2), `expires_at` age, `policy_hash` == last heartbeat ack | `policy.resync` (auto, needs enrollment) |
| 13 | `telemetry_sink` | skipped when level off; sink URL valid, HEAD ≤ 3 s, queue depth vs caps, last error class | `telemetry.flush` (auto) |
| 14 | `update_channel` | channel resolved (local vs pin); manifest verifies; release-log head ≥ seen head; `required_version_min` met | `update.check` (auto, never applies) |
| 15 | `server_stack` | `GET http://127.0.0.1:3847/api/company/health`; Docker present | manual `bash ~/.company-os-desktop/installer/install.sh` |
| 16 | `foreign_zeron` | upstream `zeron.service`, `~/.zeron`, foreign `~/.local/bin/zeron` | manual |

### 6.3 Repair semantics

`--fix` (and the UI Repair button) runs automatic fixes in check order, re-runs the check, records
`applied`, and stops at the first `Fail` with no automatic fix. Repair never downloads, changes
policy, touches credentials, widens permissions, installs third-party CLIs, or restarts under a live
run (`!sessions.any_active() && !terminals.any_open()` → `Deferred{reason:"active session"}`). Each
fix appends `{ts, check, action, outcome}` to `audit/repairs.jsonl`. CLI exit: 0 ok/warn · 1 warn
remains after `--fix` · 3 fail · 4 `--fix` ran and a fail remains. Text output: `✓|!|✗ <id>  <summary>`
plus `   fix: <command>` for every non-ok line.

---

## 7. Adapter plane (`crates/harness`, `crates/secret-broker`, `crates/proto`)

### 7.1 `HarnessAdapter` — supertrait of `Harness`, blanket impl, defaults derived from the spec

```rust
// crates/harness/src/adapter.rs
pub trait HarnessAdapter: Harness {
    fn brand(&self) -> AdapterBrand { AdapterBrand::for_id(self.id()) }
    fn capabilities(&self) -> AdapterCapabilities { AdapterCapabilities::for_id(self.id()) }
    fn detect_local_install(&self) -> Detection { if self.installed() { Detection::Installed { path: None } } else { Detection::Missing { hint: self.install_hint() } } }
    fn install_hint(&self) -> String { acp::install_hint(self.id()).unwrap_or_default() }
    fn install_or_instruct(&self) -> InstallGuidance { InstallGuidance::Instruct { command: self.install_hint(), docs_url: self.brand().docs_url } } // never spawns
    fn attach_protocol(&self) -> AttachProtocol { AttachProtocol::StdioJsonRpc }
    async fn health(&self) -> AdapterHealth { if self.installed() { AdapterHealth::Ready } else { AdapterHealth::Unavailable { error_class: ErrorClass::NotInstalled } } }
}
impl<T: Harness + ?Sized> HarnessAdapter for T {}
// AcpHarness overrides: detect_local_install (probe path), health (runtime_policy::probe_model_readiness → LoginRequired|QuotaExhausted|Ready).
// launch = run(RunRequest{resume:None}); attach_existing_session = run(RunRequest{resume:Some(id)}) (ACP session/load);
// stop = RunControls.interrupt; events = run()'s BoxStream; pause/resume = engine-side hold at the SteerMessage boundary.
```

```rust
// crates/proto/src/agent.rs (serde, all serde(default))
#[derive(Clone, Copy, Default, Serialize, Deserialize)] #[serde(rename_all = "camelCase")]
pub struct AdapterCapabilities { pub files: bool, pub terminal: bool, pub browser: bool, pub git: bool, pub mcp: bool, pub approvals: bool }
#[derive(Clone, Serialize, Deserialize)] pub struct AdapterBrand { pub vendor: String, pub icon: String, pub docs_url: Option<String> }
#[derive(Clone, Copy, Serialize, Deserialize)] #[serde(rename_all = "kebab-case")] pub enum AttachProtocol { Pty, StdioJsonRpc, WebSocket, Mcp }
#[derive(Clone, Serialize, Deserialize)] #[serde(tag = "state", rename_all = "snake_case")]
pub enum Detection { Installed { path: Option<PathBuf> }, Missing { hint: String }, Unavailable { reason: String }, Broken { reason: String } }
#[derive(Clone, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]
pub enum ErrorClass { NotInstalled, VersionUnsupported, CredentialMissing, PolicyDenied, BrokerMissing, GatewayRequired, SpawnFailed, ProtocolMismatch, Timeout, Crashed }
pub enum AdapterHealth { Ready, LoginRequired, QuotaExhausted, Unavailable { error_class: ErrorClass } }
// HarnessId gains unit variants (keeps Copy + kebab-case): Devin, CliMcp, CustomHttp. No Custom(String).
```

`HarnessDescriptor` (`crates/engine/src/registry.rs`) gains `#[serde(default)] capabilities: AdapterCapabilities`,
`brand: Option<AdapterBrand>`, `detection: Option<Detection>`, `lane: Option<HarnessExecutionLane>`,
`policy: Option<PolicyVerdict{allowed: bool, reason: Option<String>}>` — old catalogs still parse.
`set_enabled` refuses `Detection::Unavailable`/`Broken` with `harness "<id>" cannot be enabled: <reason>`.
Skew note: engines ≤ 0.2.1 cannot deserialize a chat row whose harness is `devin|cli-mcp|custom-http`;
these ids only enter rows on an engine that has them, and PARITY.md records the limitation.

### 7.2 `ModelProvider` — formalizes `PROVIDER_CAPABILITIES` + `governed_catalog`

```rust
// crates/harness/src/model_provider.rs
pub enum ModelProviderId { CompanyGateway, AnthropicSubscription, OpenAiSubscription, OpenRouter, OpenAiCompatible { name: String } }
#[async_trait] pub trait ModelProvider: Send + Sync {
    fn id(&self) -> ModelProviderId;
    fn lane(&self) -> HarnessExecutionLane;
    async fn catalog(&self) -> Result<Vec<Model>, HarnessError>;
    fn credential_ref(&self) -> Option<SecretRef>;                 // a reference, never a value
    async fn credential_present(&self, broker: &dyn SecretBroker) -> bool;
    fn admitted_by(&self, policy: &EffectiveDevicePolicy) -> bool;  // allowed_model_providers ∩ require_company_gateway
}
pub struct BrokeredProvider(pub HarnessId);   // ClaudeCode|Codex|Pi|Omp|OpenRouter rows
pub struct CompanyGatewayProvider;             // company_auth::active_governed_model
```

`require_company_gateway = true` hides every picker row whose provider ≠ `CompanyGateway`; the server
still refuses at admission (`evaluate_provider_runtime_policy`).

### 7.3 `SecretBroker` — new leaf crate `crates/secret-broker` (deps: serde, tokio, async-trait, zeroize, thiserror)

```rust
pub struct SecretRef { pub backend: SecretBackend, pub service: String /* "com.hsmii.companyos.desktop" */, pub account: String }
pub enum SecretBackend { OsKeychain, ProtectedFile, CompanySecretRef }   // CompanySecretRef resolves server-side only (PROPOSED)
pub struct SecretHandle(zeroize::Zeroizing<Vec<u8>>);                    // no Debug, Serialize, Clone
#[async_trait] pub trait SecretBroker: Send + Sync {
    async fn put(&self, r: &SecretRef, value: SecretHandle) -> Result<(), SecretError>;
    async fn present(&self, r: &SecretRef) -> Result<bool, SecretError>;                    // all doctor/UI may see
    async fn with_secret<T: Send>(&self, r: &SecretRef, f: Box<dyn FnOnce(&[u8]) -> T + Send>) -> Result<T, SecretError>;
    async fn inject(&self, r: &SecretRef, cmd: &mut tokio::process::Command, env_name: &str) -> Result<(), SecretError>; // child env at spawn only
    async fn delete(&self, r: &SecretRef) -> Result<(), SecretError>;
}
pub enum SecretError { Missing, Backend(String), Permission(String) }
```

Backends: `MacKeychainBroker` shells `security` like `crates/engine/src/agent_accounts.rs::keychain`
(15 s bound); `FileBroker` writes `device_root/secrets/<account>` 0600 (Linux default; doctor
`permissions` reports it as `warn: file-backed secret store`). Accounts used:
`device-credential`, `device-keypair`, `policy-seal-key`, `admin-bearer`, `provider/<slug>`.
The governed lane is unchanged: `company-os-provider-broker` still receives only non-secret
`COMPANY_OS_BROKER_*` env.

### 7.4 Built-ins by lane

| id | source | lane / state |
| --- | --- | --- |
| claude-code, codex, pi, omp | existing `AcpAgentSpec` | CompanyOsBroker; Available |
| openrouter | `compatible.rs` on broker name `openrouter` | CompanyOsBroker |
| generic-openai-compatible (`Local`) | `compatible.rs` | LocalDevelopment; local-personal mode only |
| cursor, grok, hermes | existing specs | `Detection::Unavailable{reason:"no governed broker adapter"}` until the parent broker gains one |
| devin | `HarnessId::Devin`, `acp/devin.rs` spec | Unavailable likewise (PREVIEW) |
| generic-cli-mcp | `HarnessId::CliMcp`, `cli_mcp.rs` | LocalDevelopment; adapter.json-driven; tools as proposals only |
| custom-http-harness | `HarnessId::CustomHttp`, `custom_http.rs` | LocalDevelopment; HTTPS only, no redirects, pinned host |

`runtime_policy.rs` gains rows for Devin/CliMcp/CustomHttp with `supports_company_os: false`. The
main.rs allow-list test (`customer_harness_selection_accepts_only_company_os_broker_adapters`) is
unchanged: a new id enters `harness_from_selection` only with its broker adapter. In company mode
(enrolled) LocalDevelopment adapters register disabled with `policy.reason = "company mode: local
lane not admitted"`; the "Any harness" form says so.

### 7.5 `adapter.json` (`adapters/<slug>/adapter.json`, slug `^[a-z0-9-]{2,32}$`; schema `install/schema/harness-adapter.v1.schema.json`, strict)

```json
{"schema":"company_os.harness_adapter.v1","slug":"my-agent","display_name":"My Agent",
 "kind":"generic-cli-mcp|custom-http-harness|generic-openai-compatible",
 "brand":{"vendor":"acme","icon":"generic","docs_url":null},
 "launch":{"command":"/opt/acme/agent","args":["acp"],"cwd":"${workspace}","env":{"ACME_HOME":"~/.acme"},
           "env_secret_refs":{"ACME_TOKEN":"provider/my-agent"}},
 "attach":{"protocol":"pty|stdio-jsonrpc|websocket|mcp","url":null,"health_regex":"^acme-agent \\d+"},
 "capabilities":{"files":true,"terminal":true,"browser":false,"git":true,"mcp":true,"approvals":false},
 "models":{"provider":"openai-compatible:my-agent"},"lane":"local_development","created_by":"form|catalog","catalog_ref":null}
```

Rules: `env` values matching `(?i)(sk-|bearer |-----BEGIN|x-hsm-|key|token|secret|password)` are
refused — `adapter.json: env "ACME_TOKEN" looks like a credential; use env_secret_refs`;
`lane` other than `local_development` refused — `adapter.json: lane must be local_development`;
`command` must be a regular file not writable by others; only `${workspace}` expands; `cwd` ⊆
workspace ∪ `root_allowlist`. Custom adapters run as `HarnessId::CliMcp|CustomHttp` with
`RunRequest.model_options["adapter_slug"]` (field verified: `crates/proto/src/agent.rs:151`).
`SaveHarnessAdapter` returns the sanitized row; secrets never return to the renderer.
`TestHarnessAdapter` runs `command --version` / the health regex, 5 s, → `{ok, error_class}`.

---

## 8. Telemetry (`crates/device/src/telemetry/{mod,events,queue,exporter,redact}.rs`)

### 8.1 Modes and gate

`TelemetryMode = LocalPersonal | OptIn | CompanyManaged`; `TelemetryLevel = Off | Minimal | Standard | Diagnostics`.
Effective level = `min(mode_cap, policy.telemetry.level, local_override)`: local-personal caps at
`Off` (no client, no queue dir, no DNS); opt-in picks `Minimal|Standard` (Diagnostics per crash by
prompt); company-managed uses `policy.telemetry.level` (default `off`). The employee can always lower
it; policy caps, never forces on. `install_id` is a fresh UUID minted at first enable, rotated by
"Delete mine"; never the engine `device-id`, never hardware/principal-derived; `device_id`,
`company_id`, principal ids never enter telemetry. Heartbeat reports `telemetry: "disabled_locally"`
so admins see the kill switch without telemetry.

### 8.2 Envelope (parent `TelemetryEnvelope` verbatim, `src/telemetry.rs:367-381`)

`{schema:"hsm.telemetry.v1", category:"technical_usage", event_type, timestamp_rfc3339, session_id,
install_id, app_version, os, arch, binary:"company-os-desktop", consent:{technical_usage:true,
account_metadata:false, conversation_content:false}, payload}`. Envelope ≤ 32 KiB, strings ≤ 512.

### 8.3 Events — typed structs only (`events.rs`); callers cannot pass `serde_json::Value`

| event_type | level | payload struct fields |
| --- | --- | --- |
| `hsm.heartbeat` (Fleet page keys on it) | minimal | `uptime_seconds, interval_seconds, daemon_state, engine_ok, install_kind, channel, policy_present, harnesses_enabled_count, disk_free_bucket ("<1g"\|"1-10g"\|"10-50g"\|">50g")` |
| `desktop.install` / `desktop.update` | minimal | `from_version?, to_version, method, signed: bool, key_id, outcome (applied\|deferred\|verify_failed\|checksum_failed\|failed), duration_ms` |
| `desktop.enroll` | minimal | `outcome (ok\|token_rejected\|unreachable\|refused), error_class?` |
| `desktop.policy_apply` | minimal | `policy_hash (16 hex), outcome (applied\|rejected_signature\|expired\|narrowed\|seal_mismatch)` |
| `desktop.ui_performance` | standard | `cold_start_ms, ui_ready_ms, attach_ms?, frame_p95_ms, jank_frames_over_100ms, route` |
| `desktop.harness_attach` | standard | `harness_id, protocol, outcome (success\|fail), error_class (ErrorClass), duration_ms` |
| `desktop.feature_used` | standard | `feature` (closed enum in `crates/ui/src/telemetry_features.rs`), `count` |
| `desktop.doctor_report` | diagnostics | `checks: [{id, status}]`, `doctor_hash` — ids and statuses only |
| `desktop.command_receipt` | diagnostics | `verb, outcome, reason_class` |
| `desktop.crash_report` (≤ 5/day; `crash_reports` policy) | diagnostics | `kind (signal\|panic), thread, frames: [≤ 32 symbol names from our crates], env_names: [allow-listed COMPANY_OS_DESKTOP_* names], home_hash (HMAC-SHA256($HOME, per-install key))` |

No log tails anywhere. Every row above is appended to `docs/company-os/TELEMETRY.md` in the same commit,
and the Settings "What we send" table is generated from `DesktopEvent::ALL` so UI and doc cannot drift.

### 8.4 Redaction gate (`redact.rs`, last step before enqueue, on the serialized bytes)

Drop the whole event and bump `state.redaction_drops` if the bytes contain `/Users/`, `/home/`,
`@`, `Bearer `, `sk-`, `-----BEGIN`, `x-hsm-`, the enrolled principal id, or a ≥ 20-char base64/hex
run outside `install_id`/`session_id`/hash fields. Paths are never emitted; `frames[]` are symbol
names only. Fixtures in `crates/device/tests/fixtures/telemetry/` carry the canary
`PROMPT_TEXT_CANARY`; a test greps them.

### 8.5 Queue and exporter

Queue: `telemetry/queue/<epoch_ms>-<seq>.jsonl` (0600, segment rolls at 1 MiB), caps 8 MiB /
5 000 events / 7 days (oldest dropped first), `cursor.json {segment, offset}`, fsync per flush.
Nothing is queued at `Off`. Exporter: one tokio task started in
`EngineCore::assemble_with_profile_locked` beside `SpacesSync` (lib.rs:274) only when level ≠ Off.
`Sink::Native{url, bearer_ref}` → `POST {url}` **one envelope per POST**, ≤ 60/min (ingest caps
32 KiB, 120/min; `fleet_telemetry.rs:40-42`); `Sink::Otlp{url, headers_ref}` → `POST {url}/v1/logs`
hand-rolled OTLP/HTTP JSON, one LogRecord per envelope (`body` = event_type, attributes =
flattened envelope, resource `service.name=company-os-desktop`). Backoff 30 s → 1 h jittered;
`Retry-After` honoured ≤ 1 h; non-429 4xx drops after 3 tries. Sink must be `https://` or
`http://127.0.0.1`, no redirects, 15 s timeout; `data_residency.allow_cloud_sinks=false` refuses
non-RFC1918/non-`.local` hosts. Company-mode default sink = the enrolled company's
`{api_base}/api/company/telemetry/v1/ingest` (404 unless `HSM_FLEET_TELEMETRY_INGEST=1` — doctor
`telemetry_sink` reports it); the vendor sink is never a silent default.

### 8.6 Kill switch

Level → `Off` (policy, local override, unenroll, uninstall, `revoke`): `state.json` is rewritten to
`off` first, the exporter's `CancellationToken` fires, in-flight buffers drop, then
`policy.telemetry.on_disable: delete|hold` (default `delete` removes the queue dir; `hold` keeps
files ≤ 7 days, never exports, then deletes). `killed_at` recorded. Off is verifiable: no queue dir,
no exporter task, zero bytes.

---

## 9. RPC and UI

### 9.1 Loopback auth (lands first; unblocks ADR 0001)

`crates/rpc/src/auth.rs`: `pub fn write_token(data_dir) -> Result<RpcToken>` writes `rpc-token`
(32 random bytes hex, 0600, temp+rename) at IPC bind and rotates it per engine start;
`pub fn read_token(data_dir) -> Result<String>`. `crates/rpc/src/server.rs::serve_ws_socket`: the
existing `reject_cross_origin` callback (server.rs:151) also requires header
`x-company-os-rpc-token` equal to the current token, else `ErrorResponse("rpc: unauthenticated local
client")` with 401 — checked in the handshake, never a first frame. Belt and braces: an accepted
socket that sends no frame within 5 s is closed. `serve_ws_listener(listener, service, token: Arc<ArcSwap<String>>)`.
`crates/rpc/src/client.rs::connect_ws(url)` gains `connect_ws_with_token(url, token)`; the headed app
reads the file (`crates/ui/src/state.rs`), CLI verbs (`sync`, `status`, `doctor`, `policy`, `telemetry`)
read the file, `memory_client` tests are unaffected. The token is uid-bound authority, not protection
from same-user malware; UI copy must not claim more.

### 9.2 Method consts (`crates/rpc/src/lib.rs::methods`; IPC-only; never in `forwardable()`)

```rust
pub const GET_DOCTOR_REPORT: &str = "GetDoctorReport";            // → DoctorReport
pub const REQUEST_REPAIR: &str = "RequestRepair";                 // {checkId?, action?} → DoctorReport; both absent = all automatic
pub const WATCH_DEVICE_HEALTH: &str = "WatchDeviceHealth";        // stream DeviceHealth, on change + every 60 s, throttled 1/s
pub const GET_DEVICE_POLICY: &str = "GetDevicePolicy";            // DevicePolicyView (ids, expiry, managed_by, allow-lists, signed, stale) — no key material
pub const RESYNC_DEVICE_POLICY: &str = "ResyncDevicePolicy";      // one authenticated pull → DevicePolicyView
pub const GET_ENROLLMENT: &str = "GetEnrollment";                 // EnrollmentView {enrolled, company_display_name, device_id, credential_id, control_key_id, expires_at}
pub const WATCH_DEVICE_COMMANDS: &str = "WatchDeviceCommands";    // stream CommandNotice (verified envelope minus signature/nonce + countdown)
pub const ACK_DEVICE_COMMAND: &str = "AckDeviceCommand";          // {commandId, delaySecs ≤ 600} — one delay per command
pub const DECIDE_DEVICE_COMMAND: &str = "DecideDeviceCommand";    // {commandId, allow} — prompt-gated verbs only
pub const GET_TELEMETRY_STATUS: &str = "GetTelemetryStatus";      // TelemetryStatus
pub const SET_TELEMETRY_LOCAL: &str = "SetTelemetryLocal";        // {level: "off"|"inherit"|"minimal"|"standard"} (never above the ceiling)
pub const EXPORT_TELEMETRY_QUEUE: &str = "ExportTelemetryQueue";  // → {path} (~/Downloads/company-os-telemetry-<date>.jsonl)
pub const DELETE_TELEMETRY_QUEUE: &str = "DeleteTelemetryQueue";  // unlinks queue + rotates install_id
pub const LIST_HARNESS_GALLERY: &str = "ListHarnessGallery";      // Vec<GalleryEntry> (descriptor + adapter.json rows)
pub const SAVE_HARNESS_ADAPTER: &str = "SaveHarnessAdapter";      // validated adapter.json → GalleryEntry
pub const DELETE_HARNESS_ADAPTER: &str = "DeleteHarnessAdapter";  // {slug}
pub const TEST_HARNESS_ADAPTER: &str = "TestHarnessAdapter";      // {slug} → {ok, errorClass}
pub const GET_INSTALL_INFO: &str = "GetInstallInfo";              // install.json + channel/pin/key_id/signature_ok
pub const GET_STARTUP_TIMINGS: &str = "GetStartupTimings";        // StartupTimings
```

`SetDevicePolicy` deliberately does not exist; no method accepts policy content or secrets from the
renderer. `UpdateStatus` gains `channel, pinned_version, signature_ok, key_id, policy_blocks_apply`.
Dispatch: `crates/engine/src/device_rpc.rs` `DeviceRpc::handles(method)` / `handle(method, params)`,
fanned out in `EngineRpc::handle` beside `CompanySurfacesRpc::handles` (`crates/engine/src/rpc.rs:1032`).
Test `device_rpc_method_names_are_stable` pins every string (mirrors
`company_surface_rpc_method_names_are_stable`, rpc/lib.rs:526).

### 9.3 UI surfaces (`crates/ui`, GPUI)

- **Health chip** `src/health.rs`: sidebar footer, four dots Engine · Policy · Telemetry · Update
  from `WatchDeviceHealth` (`HealthFacet` §6.1; `Off` is honest in local-personal mode); hover =
  reason; click → `SettingsSection::Health`.
- **Device Health** `src/settings/health.rs`: doctor table (id, status, summary, fix + Copy) and one
  primary **Repair** button (`run_doctor()` pattern from `settings/extensions.rs:326`,
  `Loadable<DoctorReport>`, inline delta); disabled during a live run.
- **Gallery** `src/settings/harness_gallery.rs` (`SettingsSection::ConnectHarness`): cards from
  `ListHarnessGallery`; states Installed / Missing (copyable hint) / Unavailable (no broker) /
  Blocked by policy ("Managed by {company}"); card → **Enable** = `SetHarnessEnabled` +
  `bump_harness_catalog(cx)`; exactly two clicks. "Any harness" form (command, args, env, cwd,
  health regex, attach protocol) → `SaveHarnessAdapter` then `TestHarnessAdapter`.
- **Telemetry** `src/settings/telemetry.rs` (`SettingsSection::Telemetry`): mode, generated "What we
  send" table, 24 h queued/sent, Export mine, Delete mine, Disable on this device.
- **Managed-by badge** `src/company/org_badge.rs`: "Managed by {company_display_name}" under the
  sidebar user block when `GetEnrollment.enrolled`; tooltip = policy id + last sync.
- **Command banner**: `render_update_strip` slot extended with `StripKind::{Update, Command}`;
  `DeviceCommandNotice` from `WatchDeviceCommands`: "Acme requested: Restart daemon (admin@…) — in 30 s
  · Details · Delay 10 min" (one delay → `AckDeviceCommand{delaySecs:600}`); prompt verbs show
  Allow / Deny → `DecideDeviceCommand`.
- **First run** `src/company/setup.rs`, `GatePhase::FirstRun` added to `crates/proto/src/view.rs:144`
  while `first-run-done` is absent: 1 server reachable? (else the installer one-liner + Retry) →
  2 enroll (`--credential-file` / token) or stay local-personal → 3 pick one installed harness →
  4 proof task through the existing composer → 5 receipt card. Skippable; re-entry from Settings.
  Maps onto the `guided_first_run` gate requirement. Nothing leaves the device until chosen; telemetry stays off.
- **Protocol handler** `zeron://connect?harness=<id>&org=<uuid>&api=<url>`: `CFBundleURLTypes` via
  `install/macos/Info.plist.additions` merged by `scripts/package-macos.sh` (PlistBuddy); Linux
  `MimeType=x-scheme-handler/zeron` in `install/linux/company-os-desktop.desktop`. Accepts `https://`
  and `http://127.0.0.1:*` for `api`; only pre-fills steps 2/3; never enrolls, never carries a token.
- `shell.rs` edits are limited to: `SettingsSection::{Health, ConnectHarness, Telemetry}` + `ALL` +
  `label()`, three nav rows (Skills/Connectors template), three outlet arms, `StripKind`, the
  `GatePhase::FirstRun` gate arm, rpc-token on connect. UI tests are state-machine unit tests
  (facet mapping, gallery two-click machine, first-run step machine, `zeron://` parser never
  launches/enrolls); GPUI has no headless click harness.

### 9.4 Perf budget

`crates/ui/src/startup_timings.rs` records process start → first frame (`cold_start_ms`) → usable
sidebar (`ui_ready_ms`) → Enable→first `AgentEvent` (`attach_ms`) → `frame_p95_ms` /
`jank_frames_over_100ms` while streaming; written to `COMPANY_OS_DESKTOP_PERF_REPORT=<path>` under
`--measure-startup`. Budgets: `ui_ready_ms ≤ 1500`, `attach_ms ≤ 2000` (mock harness), `frame_p95_ms < 100`.
`scripts/e2e-cold-start.sh` (clean data dir, e2e-smoke `wait_for` harness) fails on a miss.

---

## 10. Device policy, enrollment, heartbeat, commands, admin CLI (PREVIEW)

### 10.1 Policy document (`install/policy/default-policy.yaml`; schema `install/schema/device-policy.v1.schema.json`)

```yaml
schema: company_os.device_policy.v1
company_id: <uuid>                  # must equal the enrolled company
policy_id: <uuid>
issued_at: 2026-09-16T20:00:00Z     # anti-rollback: older than the cached issued_at is refused
expires_at: 2026-09-23T20:00:00Z    # default 7d; allowed 1h..30d
grace_seconds: 259200               # offline grace; default 72h; forced 0 when sync.mode=required
managed_by: "Acme"
allowed_harnesses: [claude-code, codex, pi, omp]          # null = inherit policy.allowed_providers
allowed_model_providers: [company-gateway]               # null = all brokered
require_company_gateway: true
telemetry: { level: off, sink: { kind: native, url: null }, on_disable: delete, employee_can_disable: true }
#   employee_can_disable: true is the only accepted value (schema enum [true]); policy caps, never forces on
update: { channel: stable, pinned_version: null, required_version_min: null, auto_apply: true }
sync: { mode: optional }            # local|optional|required
workspace: { root_allowlist: [] }   # [] = unrestricted
data_residency: { region: null, allow_cloud_sinks: false }
crash_reports: prompt               # prompt|allow|deny
remote_diagnostics: prompt          # prompt|allow|deny
heartbeat: { interval_minutes: 15 } # 1..1440
offline: { on_expiry: keep_narrow } # keep_narrow|lock
```

Wire shape: JSON. Server-side home = the `policy.device` slice inside the active RuntimePolicy
(`GET /api/company/companies/{id}/runtime-policy/active` → `.policy.device`,
`active_runtime_policy_digest` = `policy_hash`); admin edits flow through the existing
delta → activate → rollback workflow, so `resolve_effective_guardrails` stays the only resolver.

### 10.2 Precedence and enforcement

`deployment ceilings → company RuntimePolicy (allowed_providers) → policy.device → managed prefs
(hints) → policy/local.json → harness-prefs.json → per-run grant`. `policy/local.json` may set only
`update.channel`, a lower `telemetry.level`, `sync.mode=local`; other keys are ignored with a warning.
Effective harnesses = `allowed_providers ∩ allowed_harnesses ∩ installed ∩ enabled`; a device value
outside its parent layer is dropped with a warning. The engine enforces `allowed_*`,
`require_company_gateway` and `root_allowlist` before `Harness::run`
(`harness "<id>" refused by device policy <policy_id>`), and the server re-checks at admission.
Defense in depth (PROPOSED, parent must consume): the broker env gains
`COMPANY_OS_BROKER_GATEWAY_ONLY=1` and `COMPANY_OS_BROKER_ALLOWED_PROVIDERS=<csv>` so a tampered
engine cannot widen.

```rust
// crates/device/src/policy.rs
pub struct DevicePolicy { /* the YAML above, serde(deny_unknown_fields) */ }
pub struct PolicyCache { pub schema: String, pub signed: bool, pub source: PolicySource /* RuntimePolicyActive|SignedDeviceRoute */,
    pub policy_hash: String, pub issued_at: String, pub fetched_at: String, pub expires_at: String, pub policy: DevicePolicy }
pub enum PolicyState { Fresh, Stale, Expired, Locked, None }
pub fn narrow(server: &RuntimePolicyView, device: &DevicePolicy, local: &LocalPolicy) -> EffectiveDevicePolicy;
pub fn verify_and_load(paths: &DevicePaths, pinned: Option<&ControlKey>, broker: &dyn SecretBroker, now: DateTime<Utc>) -> Result<(PolicyCache, PolicyState), PolicyError>;
pub enum PolicyError { BadSignature { key_id: String }, SealMismatch, Rollback { cached_issued_at: String }, WrongCompany, Expired, Malformed(String) }
```

Cache: Phase 2 writes `policy/current.json` from the runtime-policy slice with `signed:false` and
`current.seal` (HMAC-SHA256 under `policy-seal-key` from SecretBroker); a seal mismatch refuses the
cache and falls back to the most-narrow defaults (`policy rejected: local seal mismatch`). Phase 3
writes the server-signed bytes as served + `current.sig`; `policy rejected: signature does not verify
under pinned control key <id>`; an `issued_at` older than the cached one is refused. Sync on daemon
start, every `heartbeat.interval_minutes`, when a heartbeat ack reports a newer `policy_hash`, and on
`zeron policy refresh`. Expiry lattice: past `expires_at` → chip Policy `Stale`, remote commands
refused, telemetry export stops, updates check-only, cached allow-lists still enforced (never
widened); past `expires_at + grace_seconds` with `sync.mode=required` or `on_expiry: lock` →
company-lane launches refuse `policy expired; reconnect to <managed_by> and run zeron policy refresh`;
`optional|local` keep the narrow set. 5 min skew tolerance. Unenrolled → no policy layer.

### 10.3 Enrollment

Today path (Phase 1/2, works against existing routes): the operator mints on the server host
(`hsm_daemon_credential mint <company> <device-id> company-os-desktop`, device id from `zeron doctor --json`)
and hands a 0600 bundle:

```json
{"schema":"company_os.device_enrollment_bundle.v1","company_id":"<uuid>","company_display_name":"Acme",
 "api_base":"http://127.0.0.1:3847","device_id":"<uuid or null>","agent_ref":"company-os-desktop",
 "device_credential":"<token>","credential_expires_at":"2026-12-15T00:00:00Z",
 "control_signing_public_key":"<base64 32B>","control_key_id":"9c1e2f3a"}
```

Until the PROPOSED `hsm_device_enrollment mint` bin emits this bundle, `control_signing_public_key`
is the company's run-capability verifying key copied in by the operator (interim key material); the
device pins whatever the bundle says and never re-reads `~/.hsmii`.
`zeron enroll --org <uuid> --credential-file <p>`: `zeron_engine::load_or_create_device_id` (made
`pub`) must equal `bundle.device_id` when set (`enroll: bundle is for device <id>, this device is <id>`),
mint a device Ed25519 keypair (private → SecretBroker `device-keypair`), store the credential
(`device-credential`), write `enrollment.json` (no secret), `register` on the existing route with
`execution_backend:"company_os_desktop"`, `daemon_version`, `platform`, `detected_clis`,
`metadata.device_public_key`, then policy sync. Enrolling needs no engine lock; `daemon restart`
applies it. `zeron unenroll` = best-effort deregister, delete both secrets, `enrollment.json`,
`policy/current.*`; telemetry reverts to local-personal.

Phase 3 path (PROPOSED routes): token `cosd1.<company_id>.<32B base64url>.<crc32>` minted by
`hsm_device_enrollment mint --company <uuid> --ttl 15m` (shell+DB; TTL ≤ 15 min; sha256 stored);
`zeron enroll --org <uuid> --token-stdin|--token-file` → `POST …/devices/enroll`
`{enrollment_token, device_id, device_public_key, platform, version, agent_ref}` →
`201 {company_id, company_display_name, device_credential, credential_expires_at (90d),
control_signing_public_key, control_key_id, policy_document, policy_signature}`; reuse 410, expired
401, mismatch 422. The token is burned server-side. SSO for the person stays the existing principal
binding (Console concern).

### 10.4 Heartbeat (existing `POST …/runtime/daemons/{device_id}/heartbeat`, `x-hsm-daemon-credential`)

```json
{"agent_ref":"company-os-desktop","status":"online",
 "metadata":{"schema":"company_os.device_heartbeat.v1","desktop_version":"0.3.0","install_kind":"mac_app","channel":"stable",
   "policy_id":"…","policy_hash":"…","policy_signed":true,"daemon_state":"running","engine_ready":true,"last_error_class":null,
   "disk_free_bytes":81234567890,"enrolled_user":"<principal id>","telemetry":"standard|disabled_locally|off",
   "harnesses_installed":["claude-code"],"os":"macos","arch":"arm64","doctor_hash":"9c1e…",
   "acked_through":"<command_id>","pending_receipts":["…"],"ts":"…","pop_sig":"<b64 ed25519(device key) over company_id|device_id|ts|policy_hash>"}}
```

Top-level `status` ∈ `online|idle|offline|error` (`runtime_daemons.rs:258` rejects anything else);
`daemon_state` lives in metadata. Interval from policy ± 10 % jitter; failures back off to 1 h.
Server verification of `pop_sig` is PROPOSED.

### 10.5 Remote commands (pull only; no inbound socket; never over the loopback RPC)

Wire: `{"envelope":"<base64url JSON bytes>","signature":"<base64url>","key_id":"9c1e2f3a"}` — the
device verifies the raw bytes under the pinned control key, then parses:

```json
{"schema":"company_os.device_command.v1","command_id":"<uuid>","company_id":"…","device_id":"…",
 "issued_at":"…","expires_at":"≤ issued_at + 10 min","issuer":{"principal":"…","role":"admin"},
 "verb":"restart_daemon|update|refresh_policy|collect_diagnostics|revoke","args":{"version":"0.3.1"}}
```

```rust
// crates/device/src/commands.rs
#[derive(Deserialize)] #[serde(rename_all = "snake_case")]
pub enum Verb { RestartDaemon, Update, RefreshPolicy, CollectDiagnostics, Revoke }   // `exec` fails deserialization
pub fn verify(wire: &Wire, key: &ControlKey, me: &Identity, nonces: &mut NonceLedger, policy: &PolicyState, now: DateTime<Utc>) -> Result<Command, Refusal>;
pub enum Refusal { BadSignature, WrongCompany, WrongDevice, Expired, NonceSeen, UnknownVerb, PolicyExpired, PolicyDenied(String), Deferred(String) }
```

Check order: signature → `company_id`/`device_id` match → unexpired (issued ≤ now+5 min, expiry −
issued ≤ 600 s) → nonce unseen (`audit/nonces.jsonl`, retained 24 h) → verb in the closed set →
policy gate (`update` only to a version in the signed manifest satisfying channel/pin;
`collect_diagnostics` needs `remote_diagnostics ≠ deny`, prompting on `prompt`, and ships
`desktop.doctor_report` shape only; `revoke` wipes credential, keypair, policy, queue). Every command
shows the banner (§9.3) and appends to `audit/commands.jsonl`. Receipt `{command_id, outcome:
applied|refused|deferred, reason_class, started_at, finished_at, doctor_hash, device_sig}` is posted
to the PROPOSED receipt route and appended locally, retried from the audit file until acked; a
refusal names the failed check. Polled after each heartbeat only when
`COMPANY_OS_DESKTOP_MANAGEMENT=preview`; until the PROPOSED routes exist the verifier ships against
`tests/fixtures/device/*.json` and `scripts/device-contract-mock.mjs`.

### 10.6 Admin CLI (`company-os-desktop admin …`; HTTP via `CompanyOsBinding::from_environment()`, never the local engine)

`admin login` → `verify()`, prints company/role, bearer → SecretBroker `admin-bearer` ·
`admin devices list|show <id>` → existing `GET …/runtime/daemons` filtered `agent_ref=company-os-desktop`
(`show` = row + last heartbeat metadata; receipts PROPOSED) · `admin policy set <f.yaml> [--dry-run] [--yes]`
→ schema validation, narrowing diff against the current slice (warns when `sync.mode=required` with
grace 0), then PROPOSED `POST …/runtime-policy/device` · `admin rollout pin <ver>` → same, `update.pinned_version` ·
`admin device update|restart-daemon|revoke <id>` → PROPOSED command/revoke routes. There is no
`admin devices enroll-token`: minting stays on the server host; the verb prints the exact
`hsm_device_enrollment mint` command instead. Each verb prints a receipt id or a `repair:` line.

---

## 11. CLI surface (`apps/zeron/src/main.rs`, argv[0]-aware; new modules are thin like `update_cli.rs`)

```
existing: headless | login | logout | status | sync | daemon {install [--if-changed]|uninstall [--purge]|start|stop|restart|status} | update [--check] | computer-control-permissions
update channel get | update channel set stable|beta|manual                      (update_cli.rs)
verify-release --manifest <p> --sig <p> [--release-log <p>]                     (verify_cli.rs)
doctor [--fix] [--json] [--verify-install]                                      (doctor_cli.rs)
uninstall [--purge] [--yes]                                                     (uninstall_cli.rs)
enroll --org <uuid> (--credential-file <p> | --token-stdin | --token-file <p> | --token <t>) [--api-base <url>]   (enroll_cli.rs)
unenroll [--yes]
telemetry status|on|off|flush|export [--out <p>]|purge                          (telemetry_cli.rs; reads the files, no engine)
policy show [--json] | policy refresh | policy validate <f.yaml>                (policy_cli.rs; RPC to the running engine)
admin login | devices list|show <id> | policy set <f.yaml> [--dry-run] [--yes] | rollout pin <v> | device update|restart-daemon|revoke <id>   (admin_cli.rs)
--measure-startup (headed)                                                      (perf)
```

Env: `COMPANY_OS_DESKTOP_MANAGEMENT=preview` enables inbox polling and admin mutating verbs;
`COMPANY_OS_DESKTOP_TELEMETRY_ENDPOINT` compiled vendor sink for opt-in mode;
`COMPANY_OS_DESKTOP_CHANNEL` overrides `policy/local.json` for daemons.

Exact error strings (asserted by tests):
`rpc: unauthenticated local client` · `origin not allowed on local IPC` (existing) ·
`repair action not offered: <action>` · `harness "<id>" refused by device policy <policy_id>` ·
`harness "<id>" cannot be enabled: <reason>` · `harness "<id>" refused: company gateway required` ·
`policy rejected: signature does not verify under pinned control key <id>` · `policy rejected: local seal mismatch` ·
`policy rejected: issued_at older than cached policy` · `policy expired; reconnect to <managed_by> and run zeron policy refresh` ·
`adapter.json: env "<NAME>" looks like a credential; use env_secret_refs` · `adapter.json: lane must be local_development` ·
`enroll: already enrolled with <company>; run zeron unenroll first` · `enroll: bundle is for device <id>, this device is <id>` ·
`enroll: token rejected (410 reused)` · `verify: <SigningError>` · `release older than the last verified release; refusing rollback` ·
`Cannot sign in/out while an engine is running — stop it first (\`zeron daemon stop\`)` (existing, kept).

---

## 12. File map

Paths are relative to `/Users/cno/hyper-stigmergic-morphogenesisII/external/company-os-desktop/` unless prefixed `parent:`.

**Installer, edge, packaging, signing producer**
- CREATE `install/install.sh`, `install/uninstall.sh`, `install/install.ps1` (exit 19 stub), `install/airgap-bundle.sh`
- CREATE `install/keys/cos-release-2026a.pub`, `install/keys/KEY_IDS`
- CREATE `install/schema/harness-adapter.v1.schema.json`, `install/schema/device-policy.v1.schema.json`, `install/policy/default-policy.yaml`
- CREATE `install/macos/Info.plist.additions`, `install/linux/company-os-desktop.desktop`
- CREATE `install/mdm/jamf-install.sh`, `install/mdm/com.hsmii.companyos.desktop.mobileconfig`, `install/mdm/intune-install.ps1`
- CREATE `install/tests/{install-contract,install-idempotent,install-signature,uninstall,offline-airgap,zeron-collision,success-card}.test.sh`, `install/tests/fakebin/{curl,tar,launchctl,systemctl,openssl,codesign,spctl,shasum,sha256sum}`
- REWRITE `edge/src/install.sh` (byte-identical copy); MODIFY `edge/src/index.ts:139-148` (`.sig`/`.jsonl` mutable)
- CREATE `scripts/sync-installer.sh`, `scripts/installer-sync-contract.test.sh`, `scripts/install-contract.test.sh`, `scripts/e2e-install.sh`, `scripts/e2e-update-signed.sh`, `scripts/sign-release.sh`, `scripts/telemetry-contract.test.sh`, `scripts/e2e-cold-start.sh`, `scripts/e2e-doctor-repair.sh`, `scripts/no-prompt-text-in-fixtures.test.sh`, `scripts/device-contract-mock.mjs`
- MODIFY `scripts/package-linux.sh` (drop the `~/.local` heredoc installer; ship `install/linux/*.desktop`; emit `.sig` sidecars; `.deb/.rpm` via nfpm in Phase 4), `scripts/package-macos.sh` (PlistBuddy merge of `Info.plist.additions`; fail closed on ad-hoc signing unless `ALLOW_ADHOC=1` for dev), `.github/workflows/release.yml` (sign-release step, `refresh-manifests` schedule, CycloneDX SBOM via `cargo cyclonedx`, one-release `latest.txt` overlap)

**Update crate** — CREATE `crates/update/src/signing.rs`, `crates/update/src/release_log.rs`; MODIFY `crates/update/src/lib.rs`, `crates/update/Cargo.toml`

**RPC** — CREATE `crates/rpc/src/auth.rs`, `crates/rpc/src/device.rs`, `crates/rpc/src/telemetry.rs`; MODIFY `crates/rpc/src/server.rs`, `crates/rpc/src/client.rs`, `crates/rpc/src/lib.rs` (shared: consts + `pub mod auth/device/telemetry` + stable-name test)

**Secret broker** — CREATE `crates/secret-broker/Cargo.toml`, `crates/secret-broker/src/{lib,keychain_macos,file}.rs`

**Harness / proto / registry** — CREATE `crates/harness/src/{adapter,model_provider,cli_mcp,custom_http}.rs`, `crates/harness/src/acp/devin.rs`; MODIFY `crates/harness/src/lib.rs` (`pub mod`, `pub fn` probe re-exports), `crates/harness/src/acp/mod.rs` (`pub fn probe_installed(HarnessId) -> Option<PathBuf>`, `pub fn install_hint(HarnessId) -> Option<&'static str>`, devin spec), `crates/harness/src/runtime_policy.rs` (rows), `crates/harness/src/company_auth.rs` (gateway-only/allowed-providers broker env, PROPOSED consumer), `crates/harness/Cargo.toml`; MODIFY `crates/proto/src/agent.rs` (variants + adapter types); MODIFY `crates/engine/src/registry.rs` (descriptor fields, lazy slots, `set_enabled` refusal, policy filter)

**Device crate** — CREATE `crates/device/Cargo.toml` (deps: zeron-proto, zeron-harness, zeron-update, zeron-rpc, secret-broker, ed25519-dalek, base64, hmac, sha2, reqwest, tokio, tokio-util, serde, serde_json, uuid, chrono, tracing, thiserror), `crates/device/src/{lib,paths,doctor,enrollment,policy,commands,heartbeat,audit,adapters}.rs`, `crates/device/src/telemetry/{mod,events,queue,exporter,redact}.rs`, `crates/device/tests/fixtures/telemetry/*.json`, `tests/fixtures/device/{policy,command,receipt}.json`, `tests/fixtures/release/{manifest,release-log}.json`

**Engine** — CREATE `crates/engine/src/device_rpc.rs`; MODIFY `crates/engine/src/rpc.rs` (fan-out only), `crates/engine/Cargo.toml`, `crates/engine/src/lib.rs` (shared: `pub fn load_or_create_device_id`; `DeviceServices::start` beside `SpacesSync` ~274; `Updater::spawn(.., policy_rx)` ~726; rpc-token write at bind ~794), `crates/engine/src/instance_lock.rs` (`pub fn holder_alive(data_dir) -> Option<bool>`)

**CLI** — CREATE `apps/zeron/src/{doctor_cli,enroll_cli,telemetry_cli,policy_cli,admin_cli,uninstall_cli,verify_cli}.rs`; MODIFY `apps/zeron/src/daemon.rs`, `apps/zeron/src/update_cli.rs`, `apps/zeron/Cargo.toml`, `apps/zeron/src/main.rs` (shared: subcommands, argv[0] bin_name, `zeron://` routing, `--measure-startup`; allow-list test untouched)

**UI** — CREATE `crates/ui/src/{health,startup_timings,device_command_banner,telemetry_features}.rs`, `crates/ui/src/settings/{health,telemetry,harness_gallery}.rs`, `crates/ui/src/company/{setup,org_badge}.rs`; MODIFY `crates/ui/src/state.rs`, `crates/ui/src/lib.rs`, `crates/ui/src/pickers.rs` (policy-filtered rows), `crates/ui/src/settings/harnesses.rs`, `crates/proto/src/view.rs` (`GatePhase::FirstRun`), `crates/ui/src/shell.rs` (shared, minimal arms)

**Workspace** — MODIFY `Cargo.toml` (shared: members `crates/device`, `crates/secret-broker`; workspace deps `company-os-device`, `secret-broker`)

**Docs** — CREATE `docs/device-plane/{INSTALL,DOCTOR,POLICY,TELEMETRY_DESKTOP,THREAT_MODEL,SBOM,WINDOWS}.md`; MODIFY `COMPANY_OS_FORK.md` (device-plane section; rpc auth note replaces the feasibility warning once landed), `docs/PARITY.md` (line 12 InstanceLock correction; skew note), `README.md` (CLI, alias, installer URL); parent: CREATE `docs/adr/0005-zeron-cli-alias.md`, `docs/company-os/DESKTOP_MANAGEMENT_PLANE.md`, `docs/company-os/DEVICE_POLICY_YAML.md`; MODIFY `docs/company-os/TELEMETRY.md` (desktop rows, same commit as `events.rs`), `docs/company-os/supported-capabilities.json` + `config/company-os-maturity-gates.v1.json` (preview entries, evidence rows), `docs-site/sync-manifest.json`

**Not in this fork's write set** — parent `src/company_os/{device_enrollment,device_commands,device_policy}.rs`, `src/bin/hsm_device_enrollment.rs`, migration: PROPOSED (§14). IGNORED: the untracked parent scaffold (§1.2).

---

## 13. Phases (each compiles alone on macOS + Linux, rust 1.97, shared target dir; PROPOSED routes never block)

**Phase 0 — names + trust floor (no new crates).** `install/` tree + edge byte-copy + `cmp` test;
`daemon.rs` CAPTURED_ENV fix (drop `ZERON_EDGE_TOKEN`), idempotent install, `--purge`, corrected
comment/test; `zeron` symlink + argv[0] `bin_name`; `uninstall`; `verify-release`;
`crates/update` signing.rs + release_log.rs + manifest v2 + `UpdatePolicy` (accepting unsigned for
one release with a warning); `scripts/sign-release.sh` + release.yml step (ships first);
loopback RPC token auth (§9.1). Gate: `install-contract.test.sh`, `install/tests/*`,
`e2e-install.sh` on a clean user, `e2e-update-signed.sh`, `handshake_without_token_is_rejected`.
Phase 0b (next release): `latest.txt` removed, unsigned metadata refused.

**Phase 1 — one command succeeds, doctor explains.** `crates/secret-broker`, `crates/device`
(paths, doctor, enrollment via `--credential-file`, policy cache skeleton, channel file);
`doctor [--fix] [--json]`, `enroll`/`unenroll`; `DeviceRpc` + `GetDoctorReport`/`RequestRepair`/`WatchDeviceHealth`;
health chip, Device Health page, Repair; descriptor fields, `adapter.rs`, `model_provider.rs`,
gallery + "Any harness" form + `adapter.json` (local lane); first-run gate + proof task;
`install.json`; airgap bundle; jamf script + mobileconfig; perf timers + `e2e-cold-start.sh`.
Gate: `kill_daemon_then_repair`, `repair_refuses_unoffered_action`, gallery two-click machine,
allow-list test unchanged.

**Phase 2 — policy + heartbeat (PREVIEW).** `policy.device` from `/runtime-policy/active`
(principal binding), sealed cache, expiry lattice, picker intersection, `require_company_gateway`,
channel/pin in `Updater` (watch), heartbeat on existing `runtime/daemons/*` with `doctor_hash`,
managed-by badge, admin read verbs. Gate: `org_allowlist_blocks`, stale/lock, never-widen,
`older_issued_at_is_refused`, `seal_mismatch_refuses_cache`.

**Phase 3 — telemetry + signed commands (PREVIEW, behind `COMPANY_OS_DESKTOP_MANAGEMENT=preview`).**
`crates/device/src/telemetry/*`, Settings › Telemetry, `zeron telemetry …`, TELEMETRY.md rows,
native + OTLP sinks, kill switch; command verifier + nonce ledger + banner + receipts (against
fixtures and `device-contract-mock.mjs`); signed policy route consumer; token-exchange enrollment
client; `admin` mutating verbs. Gate: `off_means_zero_bytes`, `policy_off_clears_queue`,
`poisoned_fixture_never_serializes`, `replayed_nonce_is_refused`, `exec_verb_does_not_exist`,
`wrong_device_id_is_refused`, `token_single_use`.

**Phase 4 — platform breadth.** Windows (`install.ps1` Authenticode with pinned thumbprint,
`%LOCALAPPDATA%\company-os-desktop`, per-user Scheduled Task service, `daemon.rs` Windows arms,
`package-windows.sh`, Intune win32), `.deb/.rpm` via nfpm with repo signing, notarized dmg in CI,
key-rotation drill, company harness/model catalogs (PROPOSED), `CompanySecretRef` resolution,
promotion of devin/cursor/grok/hermes only when a governed broker adapter exists. Gate:
`customer_desktop_release` maturity gate; nothing is release-supported until it passes.

---

## 14. Server routes PROPOSED (other session owns; every one is company-scoped and receipted)

| Route | Auth | Purpose |
| --- | --- | --- |
| bin `hsm_device_enrollment mint --company <uuid> --ttl 15m` / `mint-bundle <company> <device-id>` | shell+DB | mints `cosd1.…` tokens (sha256 stored) or the enrollment bundle incl. the control-signing public key; keeps the `daemon_auth.rs` bar |
| `POST /api/company/companies/{id}/devices/enroll` | enrollment token (single use) | exchanges the token for a `runtime_daemon_credentials` row + control key + signed policy; 410/401/422 |
| `GET …/devices/{device_id}/policy` | `x-hsm-daemon-credential` | returns `{policy_document (bytes), policy_signature, key_id}` = the `policy.device` slice signed under the company control key with `issued_at`/`expires_at` |
| `POST …/runtime-policy/device` | operator bearer + principal | merges the `policy.device` slice as a RuntimePolicyDelta, activates, signs, receipts |
| `GET …/devices/{device_id}/commands?after=<seq>` | daemon credential | long-poll inbox of signed envelopes (server signs with the control key; audit row per command) |
| `POST …/devices/{device_id}/commands/{command_id}/receipt` | daemon credential | device-signed receipt; settlement in the `company_os.control.v2` style |
| `POST …/devices/commands` | operator bearer + principal | admin issues `update|restart_daemon|refresh_policy|collect_diagnostics|revoke` |
| `POST …/devices/{device_id}/revoke` | operator bearer + principal | disables the credential, queues `revoke` |
| heartbeat response extension `{policy_hash, pending_commands}` and `pop_sig`/`device_public_key` verification | existing route | lets the device pull instead of poll blindly |
| `GET …/harness-catalog`, `GET …/model-catalog` | principal | control-key-signed catalogs of adapter.json objects (Phase 4) |
| `POST …/secrets/v1/resolve` | daemon credential | resolves a `CompanySecretRef` to a short-lived credential (Phase 4) |
| broker env `COMPANY_OS_BROKER_GATEWAY_ONLY`, `COMPANY_OS_BROKER_ALLOWED_PROVIDERS` | — | consumed by parent `scripts/company-os-provider-broker` (defense in depth) |
| Fleet page: read `desktop.*` events and `binary=company-os-desktop` | — | already ingests `hsm.telemetry.v1`; needs the new rows in TELEMETRY.md only |

The desktop treats every response through `CompanySurfacesClient` + viewport schema/`companyId`
checks + `redact_json`, never an ad hoc HTTP call. Tenancy stays `company_id` only; there is no org tier.

---

## 15. Tests (in-file `mod tests` for Rust; `scripts/*.test.sh` and `install/tests/*.test.sh` for shell)

**Installer / packaging**
- `scripts/install-contract.test.sh` — `bash -n`; `edge/src/install.sh` byte-equal to `install/install.sh`; requires `daemon install`, `~/.company-os-desktop/app`, `manifest.json.sig`, `release-log.jsonl`, `127.0.0.1:3847/api/company/health`, the exit-code table and 6-line card template; rejects `latest.txt`, `~/.zeron`, `zeron.service`, `[Unit]`, `ExecStart=`, `--insecure`, `skip-verif`, `--no-verify`; every failure path contains `repair:`
- `install/tests/install-signature.test.sh` — tampered `.sig` → 13, nothing staged; tampered tarball → 12, `.partial` removed; no openssl (Linux) → 13 with the apt repair line; older valid manifest behind `seen-log-head` → 13 (`refuses_rollback`); manifest past `expires_at` → 13; bundle signed by another Team ID (fake codesign) → 13 and a spy proves the binary never ran; installer key ≠ compiled key → 20 and staged dir removed
- `install/tests/install-idempotent.test.sh` — fakebin curl/tar/launchctl/systemctl; run twice: second relinks only, `device-id`/`enrollment.json`/`telemetry/` untouched, daemon restarted only on digest change, exit 0 both
- `install/tests/uninstall.test.sh` — keeps `profiles/` and `device-id`; always removes credential/keys/unit/links; `--purge` removes the data dir + queue + Keychain items (fake `security`); the fake `docker` is never invoked
- `install/tests/offline-airgap.test.sh` — `--from-bundle` with `curl` faked to exit 7 succeeds; channel `manual`; `doctor` reports `enrollment: pending`
- `install/tests/zeron-collision.test.sh` — foreign `~/.local/bin/zeron` → 18 + repair; `--replace-zeron` moves it aside and links
- `install/tests/success-card.test.sh` — exactly 6 lines on a tty; `--json` mirrors the fields; enrolled vs local variants; `token_on_argv_warns_and_stdin_wins`
- `scripts/installer-sync-contract.test.sh`, `scripts/e2e-install.sh` (fresh `$HOME` lifecycle: install → doctor 0 → rerun → uninstall → `--purge`), `scripts/e2e-update-signed.sh`
- `apps/zeron/src/daemon.rs::curl_installer_uses_fork_names`, `::captured_env_excludes_secrets` (rendered unit/plist never contains `ZERON_EDGE_TOKEN`), existing renderer tests unchanged
- `apps/zeron/src/main.rs` — argv[0] `zeron` and `company-os-desktop` parse identically; `customer_harness_selection_accepts_only_company_os_broker_adapters` untouched and green

**Update**
- `crates/update/src/signing.rs` — fixture signed by the test key passes; bit-flipped sig, unknown `key_id`, channel/version mismatch, expired manifest fail; both pinned keys accepted
- `crates/update/src/release_log.rs::head_hash_chain_verifies` — spliced line fails; `check_not_rollback` refuses an older head
- `crates/update/src/lib.rs` — `manifest_v2_requires_signature` (after the overlap release), `pinned_channel_blocks_newer`, `required_version_min_forces_apply`, `pin_absent_from_log_sets_policy_blocks_apply`, `fetch_manifest_never_reads_latest_txt`

**RPC auth**
- `crates/rpc/src/auth.rs::handshake_without_token_is_rejected` — dial without `x-company-os-rpc-token` → `rpc: unauthenticated local client`; with the file's token succeeds; Origin still rejected; `token_file_is_0600_and_rotates` — a new engine start invalidates old clients; `idle_socket_closes_after_5s`
- `crates/rpc/src/lib.rs::device_rpc_method_names_are_stable`

**Doctor / device**
- `crates/device/src/doctor.rs` — check order stable; every automatic fix idempotent (twice = same report); `model_credentials_is_bool_only` (regex over the serialized report); `doctor_hash` stable across detail changes; `repair_refuses_unoffered_action`; `repair_never_restarts_under_live_run`; `stale_lock_removed_only_when_holder_dead`; `kill_daemon_then_repair` (SIGKILL a headless engine under a temp data dir; `RequestRepair` reports `daemon.reinstall` fixed and `EngineReady` answers within 10 s; also `scripts/e2e-doctor-repair.sh`)
- `crates/device/src/policy.rs` — `intersection_never_adds` (allowed_harnesses cannot add a harness absent from allowed_providers); `org_allowlist_blocks` (`allowed_harnesses=[codex]` hides claude-code and `set_enabled(ClaudeCode)` errors `refused by device policy`); `expired_policy_narrows_only`; `lock_refuses_runs_with_exact_message`; `older_issued_at_is_refused`; `seal_mismatch_refuses_cache`; `local_json_only_narrows`; `unenrolled_is_local_personal_defaults`
- `crates/device/src/commands.rs` — `good_signature_applies`; `replayed_nonce_is_refused` (second receipt names `nonce_seen`); `expired_is_refused`; `wrong_device_id_is_refused`; `wrong_company_is_refused`; `exec_verb_does_not_exist`; `deny_policy_yields_refused_receipt`; `every_outcome_is_audited`; `receipts_retry_from_audit_file`
- `crates/device/src/enrollment.rs` — `enrollment_json_has_no_secret` (grep); `bundle_device_id_must_match`; `second_company_refused`; `token_single_use` (mock 410 → exit 17 class); `unenroll_deletes_secret_and_cache`
- `crates/device/src/heartbeat.rs::status_is_in_server_vocabulary`, `::pop_sig_verifies_under_device_key`
- `crates/secret-broker/src/lib.rs` — `protected_file_is_0600`; `with_secret_never_returns_by_value` (type-level); `present_on_missing_is_false`; `inject_sets_child_env_only`
- `crates/harness/src/adapter.rs` — blanket impl covers every `HarnessId`; Unavailable adapters cannot be enabled; `capabilities` default-serialize for old catalogs; `install_or_instruct_never_spawns`
- `crates/device/src/adapters.rs` — `refuses_literal_secret_env` (exact message); `lane_is_always_local`; `only_workspace_expands`; `bad_attach_protocol_refused`; `sha256_mismatch_is_broken`

**Telemetry**
- `crates/device/src/telemetry/mod.rs::off_means_zero_bytes` (byte-counting fake sink stays 0 across 100 emits; queue dir absent); `::policy_off_clears_queue` (50 queued, level → off, dir removed and exporter finished within one tick); `::hold_never_exports`
- `redact.rs::poisoned_fixture_never_serializes` (`PROMPT-CANARY-7f3a`, `/Users/alice`, `sk-live-…` dropped, `redaction_drops == 1`); `::crash_report_strips_env_values`; `::paths_never_emitted`
- `queue.rs` — segment roll at 1 MiB; 8 MiB cap drops oldest; cursor survives restart; 7-day purge; `crash_report_le_5_per_day`
- `exporter.rs` — one envelope per POST ≤ 60/min; 429 `Retry-After` honoured; `otlp_logrecord_snapshot`; `envelope_matches_parent` (`ParsedEnvelope` rules: UUID `install_id`, dotted `event_type`, ≤ 32 KiB, `binary=company-os-desktop`)
- `scripts/telemetry-contract.test.sh` + `scripts/no-prompt-text-in-fixtures.test.sh` — fixtures contain no prompt/transcript markers; TELEMETRY.md lists every `DesktopEvent::ALL` name (generated table diff)

**UI / perf**
- `crates/ui` state-machine tests: `HealthFacet` mapping from `DeviceHealth`; gallery card → Enable in exactly two transitions and `bump_harness_catalog` called; first-run five-step machine; `zeron://` parser accepts `http://127.0.0.1:3847`, refuses `http://example.com`, never launches or enrolls; Repair disabled while a run is active
- `scripts/e2e-cold-start.sh` — `ui_ready_ms ≤ 1500`, `attach_ms ≤ 2000`, `frame_p95_ms < 100`
- `parent: scripts/company-os-companion-install.test.mjs` (unchanged) — proves the server installer is untouched

---

## 16. Threat model summary (full text in `docs/device-plane/THREAT_MODEL.md`)

| Threat | Mitigation | Residual |
| --- | --- | --- |
| Compromised edge / MITM serves a malicious `install.sh` | TLS 1.2+, pinned keys in script + binary cross-check (exit 20), out-of-band key fingerprint page, `sha256sum -c` path on the release page | first-hop trust-on-first-use; a swapped script with a swapped key is not detected by the script itself |
| Malicious or frozen release channel | manifest + release-log signatures under compiled-in keys, `expires_at`, chain head anti-rollback, `required_version_min` | stolen signing key + stolen Developer ID needed to forge on macOS; rotation drill documented before Phase 0 ships |
| Stolen device credential | credential only in Keychain/0600 file; 90-day expiry; `revoke`; heartbeat `pop_sig` under a device keypair (server check PROPOSED) | a same-uid attacker with Keychain access can heartbeat as the device until revoked |
| Malicious policy server / stolen control key | policy verified under the key pinned at enrollment; narrow-only semantics (a hostile policy can only restrict); `issued_at` anti-rollback; seal on the cache | Phase 2 cache is TLS+bearer only (`signed:false`, visible in doctor/heartbeat) |
| Replayed / forged remote commands | signature → ids → ≤ 10 min expiry → 24 h nonce ledger → closed verbs (no `exec`) → policy gate; banner + audit; receipts device-signed | none of this exists server-side until the PROPOSED routes land |
| Local same-uid malware | rpc-token gates cross-origin and other-user dials; 0600/0700 layout; secrets never on argv | uid-bound only; UI copy must not claim more |
| Harness escape / credential leak through an adapter | governed lane unchanged (`company-os-provider-broker` basename check, non-secret env); `SecretBroker::inject` at spawn only; `adapter.json` refuses literal secrets and non-local lanes; custom adapters LocalDevelopment only | local-lane adapters are the user's own risk in local-personal mode |
| Telemetry exfiltration | typed structs, byte-level drop gate, HMAC `home_hash`, no log tails, `install_id` unlinkable to `device_id`, off = zero bytes, sinks https/loopback only | sink operator sees what TELEMETRY.md lists |
| MDM-delivered config | mobileconfig carries hints only; token via stdin from an encrypted parameter; no credential files through MDM | Jamf login-time bootstrap window shows `daemon stopped` until first login |
| Server-stack installer executed by the launcher without a signature (237597c) | out of this contract's scope; flagged to the owning session: pin a sha256 or print-only | unchanged |

---

## 17. Risks and trade-offs the implementer must know

- macOS curl installs fail closed (exit 13) until Developer ID signing runs in CI (`package-macos.sh`
  ad-hoc signs today, `ALLOW_ADHOC=1` is dev-only). That is intended; the notarized dmg is the macOS
  first-install path until then.
- The pinned release key is a new secret with no custody process; the rotation drill (both keys
  compiled in, 90-day overlap, `refresh-manifests` job) must be documented in `docs/device-plane/SBOM.md`
  before Phase 0 ships.
- Putting `policy.device` inside the active RuntimePolicy makes every device-policy edit a new
  activation (receipt + digest); acceptable for narrow-only semantics. A sibling table is a
  server-only change; the desktop reads the same shape.
- Dual spelling (`zeron` / `company-os-desktop`) is permanent debt: `ps`, launchctl and the plist say
  `company-os-desktop`; docs may say `zeron`. Recorded in parent `docs/adr/0005-zeron-cli-alias.md`.
- `HarnessId` unit variants keep `Copy` but engines ≤ 0.2.1 cannot read rows that use them
  (PARITY.md note). No `Custom(String)` variant, ever.
- Disk and toolchain pressure: two new leaf crates plus `ed25519-dalek`/`hmac`/`base64` in
  `crates/update`; verify with the shared `CARGO_TARGET_DIR` and `df` before committing. No
  `serde_jcs`, no `minisign-verify`, no opentelemetry SDK (OTLP JSON is hand-rolled).
- `offline.on_expiry: lock` or `sync.mode: required` with grace 0 will lock a laptop out of the
  company lane after the policy TTL offline; `admin policy set --dry-run` prints the warning.
- Company-managed telemetry defaults to the company's own ingest, which is 404 until that instance
  sets `HSM_FLEET_TELEMETRY_INGEST=1`; doctor reports it, admins must not assume telemetry flows.
- Custom adapters never run in company mode until a governed broker adapter exists in the parent;
  the "Any harness" form states this instead of implying otherwise.
- All of §10 is PREVIEW (ADR 0002): the platform audit of 2026-09-16 records NO-GO; nothing here
  may be described as production-ready.
