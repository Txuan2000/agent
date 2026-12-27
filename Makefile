SHELL := powershell.exe
.SHELLFLAGS := -NoProfile -ExecutionPolicy Bypass -Command

STOP := $$ErrorActionPreference = 'Stop';

RELAY_ADDR := 0.0.0.0:8084
RELAY_HOST := relay.dungeon2k.online
LAN_HOSTS := 192.168.0.104,192.168.0.101
GIT_BASH := $$env:ProgramW6432\Git\bin\bash.exe
DEVICE :=
BIN := $$env:USERPROFILE\.cargo\bin
OUT := build/windows-x64

.PHONY: help build install check test verify eval relay relay-run pi android android-install clean

help:
	@'make build            release build: dg/$(OUT)/agent.exe'
	@'make install          build, then copy agent.exe to ~/.cargo/bin'
	@'make check            agent check against the configured model server'
	@'make test             all tests that need no model server'
	@'make verify           prove the functions with requires/ensures/invariant'
	@'make eval             run every eval task (needs a model server)'
	@'make relay            relay for Windows: dg/$(OUT)/agent-relay.exe'
	@'make relay-run        run the relay here on $(RELAY_ADDR) (debug build)'
	@'make pi               arm64 relay, web page and relay.yml in deploy/relay/out'
	@'make android          APK for RELAY_HOST=$(RELAY_HOST) LAN_HOSTS=$(LAN_HOSTS)'
	@'make android-install  install the APK over Wi-Fi debugging: make android-install DEVICE=ip:port'
	@'make clean            delete dg/build'

build:
	@$(STOP) Set-Location dg; dg build --release; exit $$LASTEXITCODE

install: build
	& ./deploy/install.ps1 -Source dg/$(OUT)/agent.exe -Folder "$(BIN)"

check:
	agent check

test:
	@$(STOP) Set-Location dg; dg test src/tests.dg; exit $$LASTEXITCODE
	node dg/web/jscrypto.test.mjs
	node vscode/test/advise.test.js
	node vscode/test/cancel.test.js

verify:
	@$(STOP) Set-Location dg; dg verify src/main.dg; exit $$LASTEXITCODE

eval:
	@$(STOP) Set-Location dg; dg build src/eval.dg --release -o $(OUT)/eval.exe; exit $$LASTEXITCODE
	& ./dg/$(OUT)/eval.exe; exit $$LASTEXITCODE

relay:
	@$(STOP) Set-Location dg; dg build src/relay_main.dg --release -o $(OUT)/agent-relay.exe; exit $$LASTEXITCODE

relay-run:
	$$env:RELAY_ADDR = '$(RELAY_ADDR)'; $(STOP) Set-Location dg; dg run src/relay_main.dg; exit $$LASTEXITCODE

pi:
	@$(STOP) Set-Location dg; dg build src/relay_main.dg --release --target linux-arm64 -o build/linux-arm64/agent-relay; exit $$LASTEXITCODE
	& ./deploy/relay/pack.ps1 -Binary dg/build/linux-arm64/agent-relay

android:
	$$env:RELAY_HOST = '$(RELAY_HOST)'; $$env:LAN_HOSTS = '$(LAN_HOSTS)'; & "$(GIT_BASH)" android/build.sh

android-install:
	if (-not '$(DEVICE)') { throw 'set DEVICE=ip:port (Wireless debugging screen)' }; & "$(GIT_BASH)" android/install.sh '$(DEVICE)'

clean:
	if (Test-Path dg/build) { Remove-Item dg/build -Recurse -Force }
