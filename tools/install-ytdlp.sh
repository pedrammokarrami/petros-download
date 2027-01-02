#!/bin/sh
# Installs the external tools the media adapter (core/protocols/src/media.rs)
# drives: yt-dlp always, FFmpeg for merging split video/audio streams, and
# Deno (yt-dlp's challenge solver) with --with-deno.
#
#   sh tools/install-ytdlp.sh [--yes] [--no-ffmpeg] [--with-deno]
#
# --yes installs without asking (CI). Everything comes from the system package
# manager, pipx, or yt-dlp's official standalone binary as a last resort.
set -eu

yes=0
deno=0
ffmpeg=1
for arg in "$@"; do
  case "$arg" in
    --yes)       yes=1 ;;
    --with-deno) deno=1 ;;
    --no-ffmpeg) ffmpeg=0 ;;
    *) echo "usage: $0 [--yes] [--no-ffmpeg] [--with-deno]" >&2; exit 64 ;;
  esac
done

have() { command -v "$1" >/dev/null 2>&1; }

if [ "$(id -u)" = 0 ]; then
  sudo=""
elif have sudo; then
  sudo="sudo"
else
  sudo=""
fi

if [ "$yes" = 0 ] && [ -t 0 ]; then
  printf 'install yt-dlp (plus FFmpeg where packaged) now? [y/N] '
  read -r answer
  case "$answer" in
    y|Y|yes|YES) ;;
    *) echo "aborted"; exit 0 ;;
  esac
fi

install_ytdlp() {
  if have yt-dlp; then
    echo "yt-dlp $(yt-dlp --version) already installed"
    return 0
  fi
  case "$(uname -s)" in
    Darwin)
      if have brew; then
        brew install yt-dlp
      elif have pipx; then
        pipx install yt-dlp
      else
        echo "install Homebrew (https://brew.sh) or pipx, then re-run this script" >&2
        exit 1
      fi
      ;;
    Linux)
      if have apt-get; then
        $sudo apt-get update
        $sudo apt-get install -y --no-install-recommends yt-dlp
      elif have dnf; then
        $sudo dnf install -y yt-dlp
      elif have pacman; then
        $sudo pacman -Sy --noconfirm yt-dlp
      elif have apk; then
        $sudo apk add --no-cache yt-dlp
      elif have pipx; then
        pipx install yt-dlp
      else
        # No package manager with yt-dlp: the official standalone binary.
        mkdir -p "$HOME/.local/bin"
        curl -fsSL -o "$HOME/.local/bin/yt-dlp" \
          https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux
        chmod +x "$HOME/.local/bin/yt-dlp"
        echo "installed $HOME/.local/bin/yt-dlp - make sure ~/.local/bin is on PATH"
      fi
      ;;
    *)
      echo "unsupported platform $(uname -s): install yt-dlp from https://github.com/yt-dlp/yt-dlp" >&2
      exit 1
      ;;
  esac
}

install_ffmpeg() {
  if [ "$ffmpeg" = 0 ]; then
    return 0
  fi
  if have ffmpeg; then
    return 0
  fi
  case "$(uname -s)" in
    Darwin)
      if have brew; then
        brew install ffmpeg
      fi
      ;;
    Linux)
      if have apt-get; then
        $sudo apt-get update
        $sudo apt-get install -y --no-install-recommends ffmpeg
      elif have dnf; then
        $sudo dnf install -y ffmpeg
      elif have pacman; then
        $sudo pacman -Sy --noconfirm ffmpeg
      elif have apk; then
        $sudo apk add --no-cache ffmpeg
      fi
      ;;
  esac
  if ! have ffmpeg; then
    echo "ffmpeg not installed: split video/audio streams will not be merged" >&2
  fi
}

install_deno() {
  if [ "$deno" = 0 ]; then
    return 0
  fi
  if have deno; then
    return 0
  fi
  curl -fsSL https://deno.land/install.sh | DENO_INSTALL="$HOME/.deno" sh -
  echo "deno installed into $HOME/.deno/bin - add it to PATH"
}

install_ytdlp
install_ffmpeg
install_deno

echo
echo "yt-dlp: $(yt-dlp --version)"
if have ffmpeg; then
  ffmpeg -version 2>/dev/null | head -n 1
else
  echo "ffmpeg: not installed"
fi
if have deno; then
  deno --version | head -n 1
fi
echo
echo "the engine picks these up automatically; to pin them, set UDE_YTDLP, UDE_FFMPEG"
echo "and UDE_YTDLP_ARGS (see docs/media-extraction.md)"
