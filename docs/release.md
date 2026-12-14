# CI and releases

Every push and pull request runs the full test suite on Ubuntu with Rust 1.85.0 and the committed Cargo.lock. CI installs FFmpeg, so the real audio tests marked as ignored are included. Run the same checks locally with `cargo test --locked --all-targets -- --include-ignored`; both `ffmpeg` and `ffprobe` must be on PATH.

To release, update the package version and lockfile, commit them with LICENSE, and push a tag exactly matching the version in Cargo.toml, for example `v0.1.0`. The release workflow checks that match, runs the tests, builds all four targets, then creates a GitHub Release with generated notes. Hyphenated prerelease versions are marked as prereleases. The repository must allow GitHub Actions to create releases with contents: write. A tag mismatch, failed test, missing license, or failed build stops publication.

The build produces Linux x86-64 (musl), Windows x86-64, macOS Apple silicon, and macOS Intel archives. Each includes the executable, README, and license. SHA256SUMS.txt covers the archives; verify on Linux with `sha256sum -c SHA256SUMS.txt` or on macOS with `shasum -a 256 -c SHA256SUMS.txt`. The Linux binary uses musl for portability. The binaries do not bundle FFmpeg: audio inspection and song replacement require an independently installed ffprobe on PATH.

Run the workflow manually with Actions > Release binaries > Run workflow to test a branch or tag. Manual runs perform the tests and upload four workflow artifacts, but do not publish a GitHub Release or create a release checksum file. Artifacts are available for the repository's configured retention period. Release archives are unsigned and macOS builds are not notarized.
