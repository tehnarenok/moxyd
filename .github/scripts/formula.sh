#!/usr/bin/env bash
# Prints the Homebrew formula of a release.
# Usage: formula.sh <version> <folder with the archives>
set -euo pipefail

version=$1
dist=$2

archive() {
  local name="moxyd-$version-$1.tar.gz" sum
  # `set -e` does not apply inside `$(archive …)`.
  sum=$(shasum -a 256 "$dist/$name") || exit 1
  echo "      url \"https://github.com/tehnarenok/moxyd/releases/download/v$version/$name\""
  echo "      sha256 \"${sum%% *}\""
}

# Not inside the text below, where an error would be ignored.
macos_arm=$(archive aarch64-apple-darwin)
macos_intel=$(archive x86_64-apple-darwin)
linux_arm=$(archive aarch64-unknown-linux-gnu)
linux_intel=$(archive x86_64-unknown-linux-gnu)

cat <<EOF
# Made by the release workflow of moxyd, changes here are overwritten.
class Moxyd < Formula
  desc "Media proxy in front of S3 or a folder"
  homepage "https://github.com/tehnarenok/moxyd"
  license "Apache-2.0"

  on_macos do
    on_arm do
$macos_arm
    end
    on_intel do
$macos_intel
    end
  end

  on_linux do
    on_arm do
$linux_arm
    end
    on_intel do
$linux_intel
    end
  end

  def install
    bin.install "moxyd"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/moxyd --version")
    refute_empty shell_output("#{bin}/moxyd key generate").strip
  end
end
EOF
