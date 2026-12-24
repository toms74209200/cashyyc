#!/bin/bash
set -euo pipefail

node_version=24.24.0
difit_version=5.0.12
llvm_cov_version=0.9.4

export PATH="$HOME/.local/node/bin:$HOME/.local/bin:$PATH"
mkdir -p "$HOME/.local/bin"

command -v uv >/dev/null || curl -LsSf https://astral.sh/uv/install.sh | sh
command -v aoni >/dev/null || curl -fsSL https://raw.githubusercontent.com/toms74209200/aoni/master/install.sh | bash
command -v strace >/dev/null || { sudo apt-get update && sudo apt-get install -y strace; }

if ! command -v cargo-llvm-cov >/dev/null; then
	rustup component add llvm-tools-preview
	cargo install cargo-llvm-cov --version "$llvm_cov_version" --locked
fi

if ! command -v node >/dev/null; then
	case "$(uname -m)" in
	x86_64) arch=x64 ;;
	aarch64 | arm64) arch=arm64 ;;
	*) echo "setup-tools: unsupported architecture" >&2; exit 1 ;;
	esac
	work=$(mktemp -d)
	trap 'rm -rf "$work"' EXIT
	archive="node-v$node_version-linux-$arch.tar.xz"
	curl -fsSL "https://nodejs.org/dist/v$node_version/$archive" -o "$work/$archive"
	curl -fsSL "https://nodejs.org/dist/v$node_version/SHASUMS256.txt" -o "$work/SHASUMS256.txt"
	(cd "$work" && grep " $archive\$" SHASUMS256.txt | sha256sum -c -)
	mkdir -p "$HOME/.local/node"
	tar -xJf "$work/$archive" -C "$HOME/.local/node" --strip-components=1
	ln -sf "$HOME/.local/node/bin/"{node,npm,npx} "$HOME/.local/bin/"
fi

if ! command -v difit >/dev/null; then
	npm install -g "difit@$difit_version"
	ln -sf "$(npm prefix -g)/bin/difit" "$HOME/.local/bin/difit"
fi

git config --global url."https://github.com/".insteadOf "git@github.com:"
git config --global credential.https://github.com.helper '!gh auth git-credential'
