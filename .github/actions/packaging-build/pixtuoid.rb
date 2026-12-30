class Pixtuoid < Formula
  desc "Terminal pixel-art office for AI coding agents"
  homepage "https://github.com/pixtuoid/pixtuoid"
  license all_of: ["MIT", "OFL-1.1"]
  head "https://github.com/pixtuoid/pixtuoid.git", branch: "main"

  depends_on "pkgconf" => :build
  depends_on "rust" => :build

  on_linux do
    depends_on "alsa-lib"
  end

  deny_network_access!

  def fetch
    system "cargo", "fetch", "--locked", "--target", "host-tuple"
  end

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/pixtuoid")
    system "cargo", "install", *std_cargo_args(path: "crates/pixtuoid-hook")

    # The embedded font's license asks to travel with every copy
    # (crates/pixtuoid-scene/fonts/OFL-Fusion-Pixel.txt:59-61)
    Dir["crates/*/fonts/**/*.txt"].each do |notice|
      (prefix/"licenses"/notice.delete_prefix("crates/")).dirname.install notice
    end

    (man1/"pixtuoid.1").write Utils.safe_popen_read(bin/"pixtuoid", "man")
    generate_completions_from_executable(bin/"pixtuoid", "completions")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/pixtuoid --version")

    # The test sandbox denies binding the default endpoint under /tmp
    ENV["XDG_RUNTIME_DIR"] = testpath
    assert_match "delivered a test event", shell_output("#{bin}/pixtuoid doctor")
  end
end
