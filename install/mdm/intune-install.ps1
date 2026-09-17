# Company OS Desktop — Intune Win32 install script (Phase 4 stub, contract §3.8).
#
# Windows is deferred to Phase 4 (§13). Intune should not deploy this package
# yet: the script installs nothing and exits 19 so a mis-targeted deployment
# reports a clear failure instead of a silent no-op.
$ErrorActionPreference = "Stop"
Write-Host "intune-install: Windows installs are deferred (Phase 4); nothing was installed."
Write-Host "repair: see docs/device-plane/WINDOWS.md"
exit 19
