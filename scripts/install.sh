#!/bin/sh
# Puts the hacc binary at bin/hacc. herdr runs this after `herdr plugin install` ([[build]] in herdr-plugin.toml).
# Downloads the release build for this platform and checks its sha256; builds with cargo when no release fits.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' herdr-plugin.toml | head -n 1)
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64) target=x86_64-unknown-linux-musl ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-musl ;;
  *) target= ;;
esac
url=${HACC_RELEASE_URL:-https://github.com/seanparkcodes/herdr-accounts/releases/download/v$version}
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

mkdir -p bin
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
got=
if [ -z "${HACC_BUILD_FROM_SOURCE:-}" ] && [ -n "$target" ] &&
   curl -fsSL "$url/hacc-$target.tar.gz" -o "$tmp/h.tgz" 2>/dev/null &&
   curl -fsSL "$url/hacc-$target.tar.gz.sha256" -o "$tmp/h.sha" 2>/dev/null; then
  if [ "$(cut -d' ' -f1 "$tmp/h.sha")" != "$(sha256 "$tmp/h.tgz")" ]; then
    echo "hacc: checksum mismatch for hacc-$target.tar.gz from $url" >&2
    exit 1
  fi
  tar -xzf "$tmp/h.tgz" -C "$tmp"
  got="release v$version ($target)"
elif command -v cargo >/dev/null; then
  cargo build --release --locked --quiet
  cp target/release/hacc "$tmp/hacc"
  got="cargo build"
else
  if [ -n "${HACC_BUILD_FROM_SOURCE:-}" ]; then
    echo "hacc: HACC_BUILD_FROM_SOURCE is set but cargo is not installed" >&2
  else
    echo "hacc: no release build for $(uname -s) $(uname -m) at $url, and cargo is not installed" >&2
  fi
  exit 1
fi
mv -f "$tmp/hacc" bin/hacc
chmod +x bin/hacc
bin/hacc help >/dev/null

# Shells and agents call `hacc`. Link it into ~/.local/bin unless something else already owns that name.
link="$HOME/.local/bin/hacc"
if [ ! -e "$link" ] || { [ -L "$link" ] && case "$(readlink "$link")" in */bin/hacc) true ;; *) false ;; esac; }; then
  mkdir -p "$HOME/.local/bin"
  ln -sf "$PWD/bin/hacc" "$link"
  echo "hacc: installed from $got, linked $link"
else
  echo "hacc: installed from $got at $PWD/bin/hacc ($link exists and was left alone)"
fi
echo 'hacc: to pick accounts per shell or pane, add this line to ~/.zshenv (or ~/.bashrc with "init bash"):'
echo '  [ -x "$HOME/.local/bin/hacc" ] && eval "$("$HOME/.local/bin/hacc" init zsh)"'
echo 'hacc: the full path matters: a shell started without ~/.local/bin on PATH would skip the hook.'
