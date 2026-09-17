# Company OS Desktop — Windows installer (Phase 4, contract §1.2 / §13).
#
# This file exists so the documented URL never 404s. Windows support is
# deferred: Authenticode verification with a pinned thumbprint, the
# %LOCALAPPDATA%\company-os-desktop layout and the per-user Scheduled Task
# service are not implemented yet. This script installs nothing and exits 19,
# the same code the POSIX installer uses when it detects Windows.
$ErrorActionPreference = "Stop"
Write-Host "install: Windows installs are deferred (Phase 4); nothing was installed."
Write-Host "repair: see docs/device-plane/WINDOWS.md"
exit 19
