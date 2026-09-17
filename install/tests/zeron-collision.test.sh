#!/usr/bin/env bash
# Contract §3.2 step 1 / §15 zeron-collision: a foreign ~/.local/bin/zeron is
# never overwritten (18 + repair); --replace-zeron moves it aside and links.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

setup_sandbox
as_linux
build_release 0.3.0
printf '#!/bin/sh\necho upstream zeron\n' >"$HOME/.local/bin/zeron"
chmod 755 "$HOME/.local/bin/zeron"

case_begin "foreign zeron -> 18, nothing downloaded, file untouched"
run_installer
assert_rc 18
assert_file_contains "$ERR" "repair: sh install.sh --replace-zeron"
assert_repair_line
assert_step_not_reached 2
[[ "$(cat "$HOME/.local/bin/zeron")" == *"upstream zeron"* ]] || fail "foreign zeron was modified"
assert_missing "$DATA_DIR/install.json"
pass

case_begin "--replace-zeron moves it to zeron.upstream.bak and links ours"
run_installer --replace-zeron
assert_rc 0
assert_file_contains "$ERR" "moved foreign $HOME/.local/bin/zeron to $HOME/.local/bin/zeron.upstream.bak"
[[ "$(cat "$HOME/.local/bin/zeron.upstream.bak")" == *"upstream zeron"* ]] || fail "backup missing"
[[ -L "$HOME/.local/bin/zeron" ]] || fail "zeron is not a symlink"
[[ "$(readlink "$HOME/.local/bin/zeron")" == "$DATA_DIR/app/current/company-os-desktop" ]] || fail "zeron points elsewhere: $(readlink "$HOME/.local/bin/zeron")"
pass

case_begin "a zeron symlink into our app dir is not a collision on re-run"
run_installer
assert_rc 0
assert_file_lacks "$ERR" "moved foreign"
pass

case_begin "an upstream ~/.zeron and zeron.service are never touched"
mkdir -p "$HOME/.zeron" "$HOME/.config/systemd/user"
printf 'upstream\n' >"$HOME/.zeron/state"
printf '[Unit]\nDescription=upstream\n' >"$HOME/.config/systemd/user/zeron.service"
run_installer
assert_rc 0
[[ "$(cat "$HOME/.zeron/state")" == "upstream" ]] || fail "~/.zeron modified"
[[ -f "$HOME/.config/systemd/user/zeron.service" ]] || fail "zeron.service removed"
assert_file_lacks "$FAKEBIN_LOG" "zeron.service"
pass

finish
