# Windows Makefile (same conventions as dng-ai-gateway): recipes run in PowerShell; the Pi build runs in WSL.
#   make help
SHELL := powershell.exe
.SHELLFLAGS := -NoProfile -Command

PROFILE := release-min
PI_TARGET := aarch64-unknown-linux-musl
# Relay for local tests (agent: /rc http://<this-pc-ip>:8084)
RELAY_ADDR := 0.0.0.0:8084
# Android app: public relay host (QR links open the app) and LAN relays reached over plain HTTP
RELAY_HOST := relay.dungeon2k.online
LAN_HOSTS := 192.168.0.104,192.168.0.101
# Git Bash for the shell scripts (make may run a 32-bit PowerShell, so not $env:ProgramFiles)
GIT_BASH := $$env:ProgramW6432\Git\bin\bash.exe
# Phone for `make android-install`: ip:port from Developer options > Wireless debugging
DEVICE :=

.PHONY: help install check test eval relay relay-run pi android android-install prune clean

help:
	@'make install          cargo install the agent CLI (~/.cargo/bin/agent)'
	@'make check            agent check against the configured model server'
	@'make test             all workspace tests + the JS crypto check'
	@'make eval             agent-eval on every task (needs a model server)'
	@'make relay            agent-relay for Windows ($(PROFILE))'
	@'make relay-run        run the relay here on $(RELAY_ADDR) (debug build)'
	@'make pi               static aarch64 agent-relay + relay.yml in deploy/relay/out (WSL)'
	@'make android          APK for RELAY_HOST=$(RELAY_HOST) LAN_HOSTS=$(LAN_HOSTS)'
	@'make android-install  install the APK over Wi-Fi debugging: make android-install DEVICE=ip:port'
	@'make prune            keep only release-min builds in target/'
	@'make clean            cargo clean'

install:
	cargo install --path crates/cli --locked

check:
	agent check

test:
	cargo test --workspace
	node crates/relay/web/jscrypto.test.mjs

eval:
	cargo run --release -p agent-eval

relay:
	cargo build --profile $(PROFILE) -p agent-relay

relay-run:
	$$env:RELAY_ADDR = '$(RELAY_ADDR)'; cargo run -p agent-relay

pi:
	wsl --cd "$(CURDIR)" -e bash -lc "./deploy/relay/build-pi.sh"

android:
	$$env:RELAY_HOST = '$(RELAY_HOST)'; $$env:LAN_HOSTS = '$(LAN_HOSTS)'; & "$(GIT_BASH)" android/build.sh

android-install:
	if (-not '$(DEVICE)') { throw 'set DEVICE=ip:port (Wireless debugging screen)' }; & "$(GIT_BASH)" android/install.sh '$(DEVICE)'

# Keep only the size-optimized builds; drop debug, release and other targets.
prune:
	if (Test-Path target) { Get-ChildItem target -Directory | Where-Object Name -notin '$(PROFILE)' | Remove-Item -Recurse -Force }

clean:
	cargo clean
