# LovelyCarve development tasks. Run `just` for the catalog; prerequisites and configuration are in
# docs/DEVELOPMENT.md.
set windows-shell := ["pwsh", "-NoProfile", "-Command"]

# Windows toolchain locations. Override with environment variables or `just name=value <recipe>`;
# an empty VS_PATH lets vswhere find the latest C++ tools installation.
vs_path := env("VS_PATH", "")
openssl_dir := env("OPENSSL_DIR", "C:\\Program Files\\OpenSSL-Win64")
openssl_lib := env("OPENSSL_LIB", openssl_dir + "\\lib\\VC\\x64\\MT")
perl_bin := env("PERL_BIN", "")
opencv_dir := env("OPENCV_DIR", justfile_directory() + "\\opencv-contrib-install")
opencv_lib := env("OPENCV_LIB", "opencv_world4130")
opencv_msvc := env("OPENCV_MSVC", "vc18")
opencv_src := env("OPENCV_SRC", justfile_directory() + "\\opencv\\sources")
opencv_contrib := env("OPENCV_CONTRIB", justfile_directory() + "\\opencv_contrib-4.x\\opencv_contrib-4.x\\modules")
opencv_install := env("OPENCV_INSTALL", opencv_dir)

# Dot-source scripts/windows-env.ps1 in the shell that runs the native command: Visual Studio and
# OpenSSL for host builds, plus OpenCV for the QR/OCR (`*-full`) builds.
windows_env := ". '" + justfile_directory() + "\\scripts\\windows-env.ps1' -OpenSSLDir '" + openssl_dir + "' -OpenSSLLib '" + openssl_lib + "' -PerlBin '" + perl_bin + "' -VisualStudio -VsPath '" + vs_path + "'"
opencv_env := windows_env + " -OpenCV -OpenCVDir '" + opencv_dir + "' -OpenCVLib '" + opencv_lib + "' -OpenCVMsvc '" + opencv_msvc + "'"
cargo_env := if os() == "windows" { windows_env + "; " } else { "" }
full_env := if os() == "windows" { opencv_env + "; " } else { "" }
# QR/OCR builds use CUDA OCR (with CPU fallback) on Windows and CPU OCR elsewhere.
ocr_feature := if os() == "windows" { "ocr-cuda" } else { "ocr" }

# Tauri configuration merged into the Windows bundles, and the QR/OCR additions.
tauri_bundle_config := "--config '" + justfile_directory() + "\\src-tauri\\tauri.plugins.conf.json' --config '" + justfile_directory() + "\\src-tauri\\tauri.components.conf.json'"
tauri_full_config := justfile_directory() + "\\src-tauri\\tauri.full.conf.json"

python := if os() == "windows" { "python" } else { "python3" }
python_version := env("LOVELYCARVE_PYTHON", "3.15")
# OpenSSL's Windows libcrypto.lib is an import library even inside MT; Python
# wheels use the static library names so consumers need no OpenSSL DLL on PATH.
python_openssl_libs := env("OPENSSL_LIBS", "libssl_static:libcrypto_static")
python_openssl_lib := env("OPENSSL_LIB", openssl_dir + "\\lib\\VC\\x64\\MD")
python_cargo_env := if os() == "windows" { cargo_env + "$env:OPENSSL_LIB_DIR='" + python_openssl_lib + "'; $env:OPENSSL_LIBS='" + python_openssl_libs + "'; " } else { "" }
cli_executable := if os() == "windows" { "src-tauri/target/debug/lovelycarve-cli.exe" } else { "src-tauri/target/debug/lovelycarve-cli" }

# Crates `fmt` formats: the backend, component, plugin and Python crates and the vendored crates
# LovelyCarve maintains. Vendored crates that follow an upstream release are left as published.
fmt_crates := "src-tauri src-tauri/components plugins python " + prepend("src-tauri/vendor/", '''
    ad1 aix-jfs-reader amiga-ffs amiga-rdb amiga-reader apfs backhand bcachefs-reader befs-reader
    bitlocker case-columns classic-hfs cmpfs elephant-diffuser ewf exfat ext4-view f2fs-reader fatfs
    fatx-reader filevault gfs1-reader gfs2-reader gpt gzipf hammer-reader hammer2-reader hfsplus
    hpfs-reader ios-backup jffs2 jfs-reader kdbx lamfold lamfold-cramfs lamfold-erofs lamfold-romfs
    lamfold-udf littlefs-reader luks lzma-rs magika mfs-reader minifs minix-reader nilfs2-reader
    notatin ntfs ocfs1-reader ocfs2-reader phdi qcow2 qnx-reader refs-reader reiser4-reader
    reiserfs-reader rsqlite-vfs rufs rust-fs-bcachefs rust-fs-core sercomm-firmware smraw
    spiffs-reader sqlite-core ubidump udif unixware-bfs-reader vdi veracrypt vhd vhdx vmdk
    vmfs-reader volume-index vsc vxfs-reader xdvdfs-reader xfs-fuse xts-mode yaffs2-reader
''')

[private]
default:
    @just --list --unsorted

# Initialize the pinned plugin submodule and install frontend dependencies.
[group("setup")]
bootstrap:
    git submodule update --init --recursive
    bun install --frozen-lockfile

# Run the complete frontend checks required for a contribution, side by side, and report every failure.
[group("verify")]
verify-fe:
    bun run --parallel --no-exit-on-error 'check:*' test build

# Run the backend checks required for a contribution.
[group("verify")]
verify-rust: fmt check clippy clippy-components test test-components

# Run the plugin workspace checks.
[group("verify")]
verify-plugins: fmt clippy-plugins test-plugins

# Start Vite after preparing offline viewer assets.
[group("frontend")]
dev-fe:
    bun scripts/copy-file-viewer-assets.ts
    bun run dev

# Type-check the Vue app with vue-tsc, and the Bun scripts and Vite configs with bun check.
[group("frontend")]
typecheck:
    bun run typecheck
    bun run check:tooling

# Run frontend unit tests.
[group("frontend")]
test-fe:
    bun run test

# Type-check and build the frontend bundle.
[group("frontend")]
build-fe:
    bun run build

# Check the typed frontend IPC boundary.
[group("frontend")]
ipc-check:
    bun run check:ipc

# Check frontend module ownership and explicit cross-feature contracts.
[group("frontend")]
frontend-structure-check:
    bun run check:structure

# Check translations, interpolation parameters and untranslated template text.
[group("frontend")]
i18n-check:
    bun run check:i18n

# Refresh frontend dependencies within the reviewed manifest constraints.
[group("frontend")]
update-fe:
    bun update
    bun scripts/copy-file-viewer-assets.ts

# Upgrade both viewer packages to one exact version and refresh offline assets.
[group("frontend")]
update-file-viewer version *args:
    bun update --exact @file-viewer/vue3-full@{{ version }} @file-viewer/vite-plugin@{{ version }} {{ args }}
    bun scripts/copy-file-viewer-assets.ts

# Format the backend, the component, plugin and Python crates and the maintained vendored crates.
[group("backend")]
[windows]
fmt:
    @foreach ($crate in -split '{{ fmt_crates }}') { cargo fmt --manifest-path "$crate/Cargo.toml"; if ($LASTEXITCODE) { exit $LASTEXITCODE } }

# Format the backend, the component, plugin and Python crates and the maintained vendored crates.
[group("backend")]
[unix]
fmt:
    @for crate in {{ fmt_crates }}; do cargo fmt --manifest-path "$crate/Cargo.toml" || exit; done

# Compile-check the standalone CLI backend and the desktop build, without QR/OCR.
[group("backend")]
[working-directory("src-tauri")]
check *args:
    {{ cargo_env }}cargo check --no-default-features {{ args }}
    {{ cargo_env }}cargo check --no-default-features --features desktop {{ args }}

# Compile all explicitly registered probes and benchmarks without QR/OCR.
[group("backend")]
[working-directory("src-tauri")]
check-examples:
    {{ cargo_env }}cargo check --no-default-features --examples

# Lint the standalone CLI backend and the desktop build, without QR/OCR.
[group("backend")]
[working-directory("src-tauri")]
clippy:
    {{ cargo_env }}cargo clippy --no-default-features
    {{ cargo_env }}cargo clippy --no-default-features --features desktop

# Run backend tests; optionally pass a test filter and Cargo arguments.
[group("backend")]
[working-directory("src-tauri")]
test *args:
    {{ cargo_env }}cargo test --no-default-features {{ args }}

# Build the native components (the inference DLL) beside the backend executables; pass --release or --features ocr / ocr-cuda.
[group("backend")]
[working-directory("src-tauri/components")]
build-components *args:
    {{ cargo_env }}cargo build --locked {{ args }}

# Test the component ABI and the inference component without OCR; optionally pass a test filter and Cargo arguments.
[group("backend")]
[working-directory("src-tauri/components")]
test-components *args:
    {{ cargo_env }}cargo test --locked --workspace {{ args }}

# Lint the component workspace without OCR.
[group("backend")]
[working-directory("src-tauri/components")]
clippy-components:
    {{ cargo_env }}cargo clippy --locked --workspace --all-targets

# Refresh backend and component dependencies within the reviewed manifest constraints.
[group("backend")]
update-rust:
    cargo update --manifest-path src-tauri/Cargo.toml
    cargo update --manifest-path src-tauri/components/Cargo.toml

# Build lc-plugin-host and stage every plugin package (library and plugin.json); pass --release for bundles.
[group("plugins")]
build-plugins *args:
    {{ cargo_env }}bun scripts/build-plugins.ts {{ args }}

# Package every workspace plugin as an installable .lcpkg for this platform in dist-pack/plugins.
[group("plugins")]
pack-plugins: (build-plugins "--release")
    bun scripts/pack-plugins.ts

# Write the plugin market index-v2.json for the .lcpkg files of a directory (default dist-pack/plugins).
[group("plugins")]
[working-directory("src-tauri")]
market-index directory="dist-pack/plugins" title="LovelyCarve":
    {{ cargo_env }}cargo run --no-default-features --bin lovelycarve-cli -- plugin market index '{{ join(justfile_directory(), directory) }}' --title '{{ title }}'

# Test the SDK, lc-plugin-host and the plugins.
[group("plugins")]
test-plugins *args:
    {{ cargo_env }}cargo test --workspace --manifest-path plugins/Cargo.toml {{ args }}

# Lint the plugin workspace.
[group("plugins")]
clippy-plugins:
    {{ cargo_env }}cargo clippy --workspace --manifest-path plugins/Cargo.toml --all-targets

# Refresh the reviewed plugin workspace dependency lockfile.
[group("plugins")]
update-plugins:
    cargo update --manifest-path plugins/Cargo.toml

# Run the Tauri desktop app without QR/OCR (Windows).
[group("desktop")]
[windows]
dev: build-components build-plugins
    bun scripts/copy-file-viewer-assets.ts
    {{ windows_env }}; bun run tauri dev

# Run the Tauri desktop app with WeChat QR and CUDA OCR (Windows).
[group("desktop")]
[windows]
dev-full: (build-components "--features" "ocr-cuda") build-plugins
    bun scripts/copy-file-viewer-assets.ts
    {{ opencv_env }}; bun run tauri dev --features qrcode-wechat --config '{{ tauri_full_config }}'

# Build the desktop backend and inference component without QR/OCR (Windows).
[group("desktop")]
[windows]
[working-directory("src-tauri")]
build: build-components
    {{ windows_env }}; cargo build --no-default-features --features desktop

# Build the desktop backend with WeChat QR and the inference component with CUDA OCR (Windows).
[group("desktop")]
[windows]
[working-directory("src-tauri")]
build-full: (build-components "--features" "ocr-cuda")
    {{ opencv_env }}; $env:TAURI_CONFIG=Get-Content -Raw -LiteralPath '{{ tauri_full_config }}'; cargo build --no-default-features --features 'desktop qrcode-wechat'

# Build the desktop release bundle without QR/OCR (Windows).
[group("desktop")]
[windows]
build-release *args: (build-components "--release") (build-plugins "--release")
    pwsh -NoProfile -File scripts/prune-bundle-dlls.ps1
    {{ windows_env }}; bun run tauri build {{ tauri_bundle_config }} {{ args }}

# Build the desktop release bundle with QR/OCR, models and plugins (Windows).
[group("desktop")]
[windows]
build-release-full *args: (build-components "--release" "--features" "ocr-cuda") (build-plugins "--release")
    {{ opencv_env }}; bun run tauri build --features qrcode-wechat {{ tauri_bundle_config }} --config '{{ tauri_full_config }}' {{ args }}

# Build the macOS desktop DMG with the inference component and bundled plugins.
[group("desktop")]
[macos]
build-macos *args: (build-components "--release") (build-plugins "--release")
    bun run tauri build --bundles app,dmg {{ args }}

# Build the Linux desktop AppImage with the inference component and bundled plugins.
[group("desktop")]
[linux]
build-linux *args: (build-components "--release") (build-plugins "--release")
    bun run tauri build --bundles appimage {{ args }}

# Build and package the portable Windows desktop app.
[group("desktop")]
[windows]
pack: build-release repack

# Build and package the portable Windows desktop app with QR/OCR.
[group("desktop")]
[windows]
pack-full: build-release-full repack-full

# Package the existing desktop release without rebuilding.
[group("desktop")]
[windows]
repack:
    pwsh -NoProfile -File scripts/pack.ps1

# Package the existing desktop release with QR/OCR resources without rebuilding.
[group("desktop")]
[windows]
repack-full:
    pwsh -NoProfile -File scripts/pack.ps1 -QrOcr

# Generate platform icons and both frontend brand variants from the source images.
[group("desktop")]
icons:
    bun scripts/generate-icons.ts

# Refresh the Tauri v2 JS packages (pinned exactly, so each names its v2 range) and Rust crates together.
[group("desktop")]
update-tauri:
    bun update --exact '@tauri-apps/api@^2' '@tauri-apps/cli@^2' '@tauri-apps/plugin-dialog@^2' '@tauri-apps/plugin-fs@^2'
    cargo update --manifest-path src-tauri/Cargo.toml -p tauri -p tauri-build -p tauri-codegen -p tauri-macros -p tauri-plugin -p tauri-runtime -p tauri-runtime-wry -p tauri-utils -p tauri-plugin-deep-link -p tauri-plugin-dialog -p tauri-plugin-fs

# Run the CLI without QR/OCR.
[group("cli")]
[working-directory("src-tauri")]
run-cli *args: (build-components "--quiet")
    @{{ cargo_env }}cargo run --no-default-features --bin lovelycarve-cli -- {{ args }}

# Build the standalone release CLI (no Tauri) and inference component without QR/OCR.
[group("cli")]
[working-directory("src-tauri")]
build-cli: (build-components "--release")
    {{ cargo_env }}cargo build --no-default-features --release --bin lovelycarve-cli

# Build the standalone release CLI with WeChat QR and the inference component with OCR (CUDA on Windows, CPU elsewhere).
[group("cli")]
[working-directory("src-tauri")]
build-cli-full: (build-components "--release" "--features" ocr_feature)
    {{ full_env }}cargo build --no-default-features --features qrcode-wechat --release --bin lovelycarve-cli

# Build the development CLI and inference component and run the end-to-end tests.
[group("cli")]
test-cli: build-components
    {{ cargo_env }}cd src-tauri && cargo build --no-default-features --bin lovelycarve-cli
    {{ python }} scripts/test-cli.py {{ cli_executable }}

# Smoke-test an existing CLI executable.
[group("cli")]
smoke-cli executable:
    {{ python }} scripts/test-cli.py '{{ executable }}'

# Regenerate the agent skill's command reference from the CLI command tree.
[group("cli")]
[working-directory("src-tauri")]
update-cli-skill:
    {{ cargo_env }}cargo test --no-default-features --lib cli::skill_tests::update_command_reference -- --ignored --exact

# Build and package the Windows CLI without QR/OCR; pass -Arm64 on ARM64.
[group("cli")]
[windows]
pack-cli *args: build-cli (build-plugins "--release")
    pwsh -NoProfile -File scripts/pack-cli.ps1 {{ args }}

# Build and package the full Windows CLI with QR/OCR and plugins.
[group("cli")]
[windows]
pack-cli-full: build-cli-full (build-plugins "--release")
    pwsh -NoProfile -File scripts/pack-cli.ps1 -RequireQrOcr

# Package an existing Windows CLI release using its actual capabilities.
[group("cli")]
[windows]
repack-cli:
    pwsh -NoProfile -File scripts/pack-cli.ps1

# Stage the existing Windows CLI release and runtime beside the agent skill.
[group("cli")]
[windows]
stage-cli-skill:
    pwsh -NoProfile -File scripts/pack-cli.ps1 -StageSkill

# Install the read-only Python package into python/.venv using uv's interpreter.
[group("python")]
develop-python:
    {{ python_cargo_env }}uv sync --project python --python {{ python_version }}

# Build an installable Python wheel (no desktop or QR/OCR features).
[group("python")]
build-python:
    {{ python_cargo_env }}uv build --project python --python {{ python_version }} --wheel --out-dir dist-pack/python

# Verify the installed Python package against synthetic disk and archive fixtures.
[group("python")]
test-python: develop-python
    uv run --project python --no-sync python -m unittest discover -s python/tests -v

# Lint the Python binding without changing the desktop build.
[group("python")]
clippy-python *args:
    {{ python_cargo_env }}cargo clippy --manifest-path python/Cargo.toml {{ args }} -- -D warnings

# Test a crate under src-tauri/vendor by directory name, e.g. `just test-vendor ewf`; append a test filter or Cargo arguments.
[group("vendor")]
test-vendor crate *args:
    cargo test --manifest-path src-tauri/vendor/{{ crate }}/Cargo.toml {{ args }}

# Lint every target of a crate under src-tauri/vendor; append Cargo arguments, or `-- -D warnings` to fail on warnings.
[group("vendor")]
clippy-vendor crate *args:
    cargo clippy --manifest-path src-tauri/vendor/{{ crate }}/Cargo.toml --all-targets {{ args }}

# Run a backend example without QR/OCR.
[group("tools")]
[working-directory("src-tauri")]
run-example name *args:
    @{{ cargo_env }}cargo run --no-default-features --example {{ name }} -- {{ args }}

# Run an example with release-fast and one Cargo build job.
[group("tools")]
[working-directory("src-tauri")]
run-example-fast name *args:
    @{{ cargo_env }}cargo run --jobs 1 --no-default-features --profile release-fast --example {{ name }} -- {{ args }}

# Compare the Rust ReFS port against the explicitly enabled legacy DLL oracle.
[group("tools")]
[working-directory("src-tauri")]
probe-refs *args:
    @{{ cargo_env }}cargo run --no-default-features --features refs-dll-oracle --example probe_refs_rust -- {{ args }}

# Run the ReFS probe tests against the explicitly enabled legacy DLL oracle.
[group("tools")]
[working-directory("src-tauri")]
test-refs-oracle *args:
    @{{ cargo_env }}cargo test --no-default-features --features refs-dll-oracle --example probe_refs_rust {{ args }}

# Inspect a raw NTFS volume's VSS header, stores and raw block/range metadata.
[group("tools")]
[working-directory("src-tauri/vendor/vsc")]
probe-vsc *args:
    cargo run --example inspect -- {{ args }}

# Compare generated pyvshadow whole-volume and range dumps (see src-tauri/vendor/vsc/tests/oracle/README.md).
[group("tools")]
[working-directory("src-tauri/vendor/vsc")]
compare-vsc directory count:
    cargo run --release --example differential -- {{ directory }} {{ count }}

# Show the resolved Visual Studio and OpenCV paths.
[group("opencv")]
qr-env:
    @echo "VS_PATH        = {{ vs_path }}"
    @echo "OPENCV_DIR     = {{ opencv_dir }}"
    @echo "OPENCV_LIB     = {{ opencv_lib }}"
    @echo "OPENCV_MSVC    = {{ opencv_msvc }}"
    @echo "OPENCV_SRC     = {{ opencv_src }}"
    @echo "OPENCV_CONTRIB = {{ opencv_contrib }}"
    @echo "OPENCV_INSTALL = {{ opencv_install }}"

# Build contrib OpenCV from source into OPENCV_INSTALL.
[group("opencv")]
[windows]
build-opencv-contrib:
    pwsh -NoProfile -File scripts/build_opencv_contrib.ps1 -VsPath '{{ vs_path }}' -Src '{{ opencv_src }}' -Contrib '{{ opencv_contrib }}' -Install '{{ opencv_install }}'

# Decode a QR image with the WeChat detector.
[group("opencv")]
[windows]
[working-directory("src-tauri")]
qr-test image count="1":
    {{ opencv_env }}; cargo run --no-default-features --features qrcode-wechat --example qr_test -- '{{ image }}' {{ count }}
