-include local.mk

TARGET := aarch64-unknown-linux-gnu
PI_USER ?= pi
PI_IPV4 = $(subst ., ,$(word 3,$(shell ip -4 -br addr show wlp0s20f3 2>/dev/null)))
PI_HOST ?= $(if $(PI_IPV4),$(word 1,$(PI_IPV4)).$(word 2,$(PI_IPV4)).$(word 3,$(PI_IPV4)).216)
SCREEN ?= offline-update
VEHICLES ?=

SSHPASS := $(if $(PI_PASS),sshpass -p "$(PI_PASS)" ,)
SSH := $(SSHPASS)ssh $(PI_USER)@$(PI_HOST)
SCP := $(SSHPASS)scp
SUDO := $(if $(PI_PASS),sudo -S,sudo)
PIPE_PASS := $(if $(PI_PASS),printf '%s\n' "$(PI_PASS)" | ,)

ifeq ($(SCREEN),remote-upload)
SYSTEMD_PROPS := --property=EnvironmentFile=/home/pi/epaper.env --property=WorkingDirectory=/home/pi
VEHICLE_ARGS := $(addprefix --vehicle ,$(VEHICLES))
else
SYSTEMD_PROPS := --property=WorkingDirectory=/home/pi
VEHICLE_ARGS :=
endif

.PHONY: build test lint run deploy

build:
	cargo build

test:
	cargo test

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

run:
	@bash -c 'eval "$$(grep "^export " local.mk 2>/dev/null)"; exec cargo run --bin epaper -- $(SCREEN) $(VEHICLE_ARGS)'

deploy:
	cargo build --release --target $(TARGET) --bin epaper
	@$(SCP) target/$(TARGET)/release/epaper $(PI_USER)@$(PI_HOST):/home/pi/epaper.tmp
ifeq ($(SCREEN),remote-upload)
	@sed -n 's/^export //p' local.mk | $(SSH) "umask 077 && cat > /home/pi/epaper.env.tmp && chmod 0600 /home/pi/epaper.env.tmp && mv /home/pi/epaper.env.tmp /home/pi/epaper.env"
endif
	@$(PIPE_PASS)$(SSH) "$(SUDO) sh -c 'systemctl stop epaper 2>/dev/null || true; systemctl reset-failed epaper 2>/dev/null || true; chmod 0755 /home/pi/epaper.tmp && mv /home/pi/epaper.tmp /home/pi/epaper && systemd-run --unit=epaper $(SYSTEMD_PROPS) /home/pi/epaper $(SCREEN) $(VEHICLE_ARGS)'"
