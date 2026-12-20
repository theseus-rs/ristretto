# Ready-to-submit Homebrew Core formula template (Formula/r/ristretto.rb).
# Before opening the PR to Homebrew/homebrew-core:
#   1. Cut a release tag (e.g. v0.38.0) containing the tls-rustls-aws-lc-rs defaults.
#   2. Update `url` to that release tag archive and replace `sha256` with its SHA-256 digest:
#        curl -LsSf https://github.com/theseus-rs/ristretto/archive/refs/tags/vX.Y.Z.tar.gz | shasum -a 256
#   3. Copy to `Formula/r/ristretto.rb` in a fork of `Homebrew/homebrew-core` (removing this header).
#   4. Verify locally:
#        brew install --build-from-source --verbose Formula/r/ristretto.rb
#        brew test Formula/r/ristretto.rb
#        brew audit --new --formula Formula/r/ristretto.rb
class Ristretto < Formula
  desc "Java Virtual Machine (JVM) and JDK toolchain written in Rust"
  homepage "https://theseus-rs.github.io/ristretto/"
  url "https://github.com/theseus-rs/ristretto/archive/refs/tags/v0.38.0.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license any_of: ["Apache-2.0", "MIT"]
  head "https://github.com/theseus-rs/ristretto.git", branch: "main"

  keg_only :shadowed_by_macos

  depends_on "cmake" => :build
  depends_on "rust" => :build

  on_linux do
    depends_on "pkgconf" => :build
    depends_on "alsa-lib"

    conflicts_with "openjdk", because: "both install Java toolchain binaries"
  end

  def install
    ENV["CARGO_TARGET_DIR"] = buildpath/"target"

    cli_crates = %w[
      ristretto_appletviewer
      ristretto_jar
      ristretto_jarsigner
      ristretto_java
      ristretto_javac
      ristretto_javadoc
      ristretto_javap
      ristretto_javaws
      ristretto_jdb
      ristretto_jdeprscan
      ristretto_jdeps
      ristretto_jfr
      ristretto_jimage
      ristretto_jlink
      ristretto_jmod
      ristretto_jnativescan
      ristretto_jshell
      ristretto_keytool
      ristretto_lsp
      ristretto_serialver
    ]

    cli_crates.each do |crate|
      system "cargo", "install", *std_cargo_args(path: crate)
    end
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/java --version")

    (testpath/"src/java/lang/Object.java").write <<~JAVA
      package java.lang;
      public class Object {}
    JAVA
    (testpath/"src/Hello.java").write <<~JAVA
      public class Hello {
        public static int answer() {
          return 42;
        }
      }
    JAVA

    out_dir = testpath/"classes"
    system bin/"javac", "--system", "none", "-d", out_dir,
           testpath/"src/java/lang/Object.java",
           testpath/"src/Hello.java"
    assert_path_exists out_dir/"Hello.class"

    javap_out = shell_output("#{bin}/javap -c #{out_dir}/Hello.class")
    assert_match "public static int answer();", javap_out

    jar_path = testpath/"hello.jar"
    system bin/"jar", "--create", "--file", jar_path, "-C", out_dir, "Hello.class"
    assert_match "Hello.class", shell_output("#{bin}/jar --list --file #{jar_path}")
  end
end
