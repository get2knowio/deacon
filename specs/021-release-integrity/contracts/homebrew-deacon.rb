# Mirror of the Formula/deacon.rb to open against get2knowio/homebrew-tap.
# Copy to Formula/deacon.rb in a tap checkout. Do not merge that PR without
# owner approval. Digests are from the published v0.5.0 SHA256SUMS
# (2026-12-13). brew audit / brew test were NOT RUN on the authoring host.
class Deacon < Formula
  desc "Development Containers CLI"
  homepage "https://github.com/get2knowio/deacon"
  version "0.5.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/get2knowio/deacon/releases/download/v0.5.0/deacon-v0.5.0-aarch64-apple-darwin.tar.gz"
      sha256 "c69b227b2d88e58a4d0273a6306ad56b45d0e6dfb4449ea496450b8e41a7ea39"
    else
      url "https://github.com/get2knowio/deacon/releases/download/v0.5.0/deacon-v0.5.0-x86_64-apple-darwin.tar.gz"
      sha256 "7fd307cadd9f47ccea847f50b9d949ca792e46d78e683c75d9ff950aac961972"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/get2knowio/deacon/releases/download/v0.5.0/deacon-v0.5.0-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "fd095713ec7eba38227510224c0bb277ebe6880023794aa9de98a492b69b9575"
    else
      url "https://github.com/get2knowio/deacon/releases/download/v0.5.0/deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2"
    end
  end

  def install
    bin.install "deacon"
  end

  test do
    assert_match "deacon 0.5.0", shell_output("#{bin}/deacon --version")
  end
end
