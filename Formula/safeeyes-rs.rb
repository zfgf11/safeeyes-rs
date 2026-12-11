class SafeeyesRs < Formula
  desc "Native break reminder with fullscreen overlay and menu bar item"
  homepage "https://safeeyes-rs.zfgf.uk/"
  # Switch to a tagged release tarball + sha256 once macOS support is tagged in a release.
  url "https://github.com/zfgf11/safeeyes-rs.git",
      branch: "macos"
  version "0.2.0-macos"
  license "MIT"
  head "https://github.com/zfgf11/safeeyes-rs.git", branch: "macos"

  depends_on "rust" => :build
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
  end

  service do
    run [opt_bin/"safeeyes-rs"]
    keep_alive successful_exit: false
    process_type :interactive
    log_path var/"log/safeeyes-rs.log"
    error_log_path var/"log/safeeyes-rs.log"
  end

  test do
    assert_match "safeeyes-rs", shell_output("#{bin}/safeeyes-rs --version")
  end
end
