//! The market end to end on a local market directory in place of the
//! official index: an index generated from packages, listed against the
//! installed plugins, downloaded with its digest checked, inspected and
//! installed.

use std::{io::Write as _, path::Path};

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    runtime, PackageInfo, Plugin,
};

use super::*;
use crate::core::extensions::plugin::{digest_file, PackageChange};

const PLUGIN_ID: &str = "org.test.market";
/// The version the in-process library reports (the one the tests install).
const SERVED_VERSION: &str = "1.0.0";

fn market_plugin() -> Plugin {
    Plugin::new(PLUGIN_ID)
        .name("市场测试")
        .description("测试")
        .icon(lovelycarve_plugin::icon::EXAMPLE_ICON)
}

unsafe extern "C" fn market_entry(host: *const HostApiV1, plugin: *mut PluginApiV1) -> i32 {
    unsafe {
        runtime::entry(
            host,
            plugin,
            market_plugin,
            PackageInfo {
                version: SERVED_VERSION,
                license: None,
            },
        )
    }
}

/// A library header of this build's platform, so the package offers it.
fn native_library() -> (String, Vec<u8>) {
    library_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// The file name and header of a library built for `os` and `arch` (Rust's
/// names; `x86_64` or `aarch64`).
fn library_for(os: &str, arch: &str) -> (String, Vec<u8>) {
    let x86_64 = arch == "x86_64";
    match os {
        "windows" => {
            let mut bytes = vec![0_u8; 0x100];
            bytes[..2].copy_from_slice(b"MZ");
            bytes[0x3C..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
            bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
            let machine: u16 = if x86_64 { 0x8664 } else { 0xAA64 };
            bytes[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
            ("market.dll".to_owned(), bytes)
        }
        "macos" => {
            let mut bytes = vec![0_u8; 32];
            bytes[..4].copy_from_slice(&0xFEED_FACF_u32.to_le_bytes());
            let cpu: u32 = if x86_64 { 0x0100_0007 } else { 0x0100_000C };
            bytes[4..8].copy_from_slice(&cpu.to_le_bytes());
            ("libmarket.dylib".to_owned(), bytes)
        }
        _ => {
            let mut bytes = vec![0_u8; 64];
            bytes[..4].copy_from_slice(b"\x7fELF");
            bytes[5] = 1;
            let machine: u16 = if x86_64 { 0x3E } else { 0xB7 };
            bytes[18..20].copy_from_slice(&machine.to_le_bytes());
            ("libmarket.so".to_owned(), bytes)
        }
    }
}

fn write_package(path: &Path, version: &str, (library, bytes): (String, Vec<u8>)) {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).expect("package"));
    let options = zip::write::SimpleFileOptions::default();
    let version: &'static str = Box::leak(version.to_owned().into_boxed_str());
    let mut descriptor = market_plugin().descriptor(&PackageInfo {
        version,
        license: None,
    });
    descriptor.library = "market".to_owned();
    for (name, content) in [
        (
            "plugin.json".to_owned(),
            serde_json::to_vec(&descriptor).expect("descriptor"),
        ),
        (library, bytes),
        (
            "locales/en.toml".to_owned(),
            b"\"plugin.name\" = \"Market test\"\n\"analyzer.none\" = \"x\"\n".to_vec(),
        ),
    ] {
        writer.start_file(name, options).expect("entry");
        writer.write_all(&content).expect("content");
    }
    writer.finish().expect("finish");
}

struct Market {
    _data: tempfile::TempDir,
    _install: tempfile::TempDir,
    directory: tempfile::TempDir,
    market: PluginMarket,
    manager: PluginManager,
}

async fn market() -> Market {
    let data = tempfile::tempdir().expect("data");
    let install = tempfile::tempdir().expect("install");
    let directory = tempfile::tempdir().expect("market directory");
    write_package(
        &directory.path().join("market-1.0.0.lcpkg"),
        "1.0.0",
        native_library(),
    );
    generate_index(directory.path(), "实验室", None).expect("index");
    let location = SourceLocation::parse(&directory.path().to_string_lossy()).expect("location");
    let market = PluginMarket::reading(data.path(), location);
    let manager = PluginManager::discover(&[], Some(install.path().to_owned())).expect("manager");
    manager.serve_in_process(PLUGIN_ID, market_entry);
    Market {
        _data: data,
        _install: install,
        directory,
        market,
        manager,
    }
}

#[test]
fn the_market_reads_the_official_index() {
    let data = tempfile::tempdir().expect("data");
    let market = PluginMarket::new(data.path()).expect("market");
    assert_eq!(market.location.key(), OFFICIAL_INDEX);
}

#[tokio::test]
async fn a_local_market_lists_downloads_and_installs() {
    let fixture = market().await;
    let listing = fixture
        .market
        .catalog(&fixture.manager, false)
        .await
        .expect("catalog");
    assert_eq!(listing.title, "实验室");
    let package = &listing.packages[0];
    assert_eq!(
        (
            package.id.as_str(),
            package.latest.as_deref(),
            package.status,
            package.description.as_deref()
        ),
        (
            PLUGIN_ID,
            Some("1.0.0"),
            MarketStatus::NotInstalled,
            Some("测试")
        )
    );
    // Only the name and description translations reach the index.
    assert_eq!(
        package.locales["en"].keys().collect::<Vec<_>>(),
        vec!["plugin.name"]
    );

    let download = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "1.0.0")
        .await
        .expect("download");
    assert_eq!(download.inspection.change, PackageChange::New);
    assert_eq!(
        digest_file(Path::new(&download.archive))
            .expect("digest")
            .sha256,
        download.sha256
    );
    fixture
        .manager
        .install(download.archive.clone().into(), &download.sha256)
        .await
        .expect("install");
    fixture.market.release(&download.sha256).expect("release");
    assert!(!Path::new(&download.archive).exists());
    let listing = fixture
        .market
        .catalog(&fixture.manager, false)
        .await
        .expect("catalog");
    assert_eq!(listing.packages[0].status, MarketStatus::Installed);

    // An unchanged directory gives the same index.
    let index = fixture.directory.path().join(INDEX_FILE);
    let before = std::fs::read(&index).expect("index");
    generate_index(fixture.directory.path(), "实验室", None).expect("again");
    assert_eq!(std::fs::read(&index).expect("index"), before);
}

#[tokio::test]
async fn a_version_the_cached_index_lacks_is_read_again() {
    let fixture = market().await;
    fixture
        .market
        .catalog(&fixture.manager, false)
        .await
        .expect("first read");
    // Published after the index was read.
    write_package(
        &fixture.directory.path().join("market-1.1.0.lcpkg"),
        "1.1.0",
        native_library(),
    );
    generate_index(fixture.directory.path(), "实验室", None).expect("index");
    let download = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "1.1.0")
        .await
        .expect("read again");
    assert_eq!(download.inspection.version, "1.1.0");
    fixture.market.release(&download.sha256).expect("release");
    let error = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "9.9.9")
        .await
        .expect_err("not listed");
    assert!(
        matches!(error, MarketError::UnknownVersion { .. }),
        "{error}"
    );
}

#[tokio::test]
async fn downloads_must_match_what_the_index_lists() {
    let fixture = market().await;
    fixture
        .market
        .catalog(&fixture.manager, false)
        .await
        .expect("first read");
    let index_path = fixture.directory.path().join(INDEX_FILE);
    let mut index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).expect("index")).expect("json");

    // The listed digest is not the file's.
    let listed = index["packages"][0]["versions"][0]["packages"][0]["sha256"].clone();
    index["packages"][0]["versions"][0]["packages"][0]["sha256"] = "c".repeat(64).into();
    std::fs::write(&index_path, serde_json::to_vec(&index).expect("json")).expect("write");
    // The cached index still lists the right digest until a refresh.
    let cached = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "1.0.0")
        .await
        .expect("cached index");
    fixture.market.release(&cached.sha256).expect("release");
    fixture
        .market
        .catalog(&fixture.manager, true)
        .await
        .expect("refresh");
    let error = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "1.0.0")
        .await
        .expect_err("digest mismatch");
    assert!(matches!(error, MarketError::Integrity { .. }), "{error}");

    // The right bytes, but the package is another version.
    index["packages"][0]["versions"][0]["packages"][0]["sha256"] = listed;
    index["packages"][0]["versions"][0]["version"] = "1.0.1".into();
    std::fs::write(&index_path, serde_json::to_vec(&index).expect("json")).expect("write");
    fixture
        .market
        .catalog(&fixture.manager, true)
        .await
        .expect("refresh");
    let error = fixture
        .market
        .download(&fixture.manager, PLUGIN_ID, "1.0.1")
        .await
        .expect_err("version mismatch");
    assert!(matches!(error, MarketError::Mismatch { .. }), "{error}");
    assert_eq!(
        std::fs::read_dir(fixture.market.downloads.as_path())
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "rejected downloads are removed"
    );
}

/// A declarative package has no library: the index offers it once, for any
/// platform, and this platform downloads and inspects it.
#[tokio::test]
async fn a_declarative_package_is_offered_for_any_platform() {
    let data = tempfile::tempdir().expect("data");
    let install = tempfile::tempdir().expect("install");
    let directory = tempfile::tempdir().expect("market directory");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/declarative/examples/linux-groups");
    let descriptor = lovelycarve_plugin::declarative::load(&source).expect("package");
    let mut writer = zip::ZipWriter::new(
        std::fs::File::create(directory.path().join("linuxgroups-1.0.0.lcpkg")).expect("package"),
    );
    writer
        .start_file("plugin.json", zip::write::SimpleFileOptions::default())
        .expect("entry");
    writer
        .write_all(&serde_json::to_vec(&descriptor).expect("descriptor"))
        .expect("content");
    writer.finish().expect("finish");
    generate_index(directory.path(), "实验室", None).expect("index");
    let index =
        MarketIndex::parse(&std::fs::read(directory.path().join(INDEX_FILE)).expect("index"))
            .expect("parse");
    assert_eq!(index.format, 2);
    assert_eq!(
        index.packages[0].versions[0].packages[0].platform,
        crate::core::extensions::plugin::ANY_PLATFORM
    );
    let location = SourceLocation::parse(&directory.path().to_string_lossy()).expect("location");
    let market = PluginMarket::reading(data.path(), location);
    let manager = PluginManager::discover(&[], Some(install.path().to_owned())).expect("manager");
    let listing = market.catalog(&manager, false).await.expect("catalog");
    assert_eq!(listing.packages[0].latest.as_deref(), Some("1.0.0"));
    let download = market
        .download(&manager, &descriptor.id, "1.0.0")
        .await
        .expect("download");
    assert_eq!(download.inspection.blocked, None);
    assert_eq!(download.inspection.change, PackageChange::New);
    market.release(&download.sha256).expect("release");
}

/// A release packs every plugin once per platform it ships on, as
/// `<id>-<version>-<platform>.lcpkg` (`scripts/pack-plugins.ts` names the
/// platform from the library header, as the index does): the index lists
/// the version for all of them, each under the file named for it, and this
/// platform downloads its own.
#[tokio::test]
async fn release_packages_list_every_platform_under_their_names() {
    const PLATFORMS: [&str; 6] = [
        "linux-aarch64",
        "linux-x86_64",
        "macos-aarch64",
        "macos-x86_64",
        "windows-aarch64",
        "windows-x86_64",
    ];
    let package_name = |platform: &str| format!("{PLUGIN_ID}-1.0.0-{platform}.lcpkg");
    let data = tempfile::tempdir().expect("data");
    let install = tempfile::tempdir().expect("install");
    let directory = tempfile::tempdir().expect("market directory");
    for platform in PLATFORMS {
        let (os, arch) = platform.split_once('-').expect("<os>-<arch>");
        write_package(
            &directory.path().join(package_name(platform)),
            "1.0.0",
            library_for(os, arch),
        );
    }
    generate_index(directory.path(), "实验室", None).expect("index");
    let index =
        MarketIndex::parse(&std::fs::read(directory.path().join(INDEX_FILE)).expect("index"))
            .expect("parse");
    let listed: Vec<(String, String)> = index.packages[0].versions[0]
        .packages
        .iter()
        .map(|artifact| (artifact.platform.clone(), artifact.url.clone()))
        .collect();
    assert_eq!(
        listed,
        PLATFORMS
            .map(|platform| (platform.to_owned(), package_name(platform)))
            .to_vec()
    );

    let location = SourceLocation::parse(&directory.path().to_string_lossy()).expect("location");
    let market = PluginMarket::reading(data.path(), location);
    let manager = PluginManager::discover(&[], Some(install.path().to_owned())).expect("manager");
    let download = market
        .download(&manager, PLUGIN_ID, "1.0.0")
        .await
        .expect("download");
    let native = directory.path().join(package_name(&current_platform()));
    assert_eq!(
        download.sha256,
        digest_file(&native).expect("digest").sha256
    );
    market.release(&download.sha256).expect("release");
}

/// linuxinfo as a market directory lists it (`LOVELYCARVE_TEST_MARKET`: a
/// directory with `index-v2.json` and its packages, such as the plugin site's
/// `docs/`): it installs from the index into a scratch root and its library
/// starts and matches its `plugin.json`. Needs the `lc-plugin-host` of a
/// plugin build.
#[tokio::test]
async fn linuxinfo_installs_from_the_index_when_the_market_is_set() {
    let Some(directory) = std::env::var_os("LOVELYCARVE_TEST_MARKET") else {
        return;
    };
    let data = tempfile::tempdir().expect("data");
    let install = tempfile::tempdir().expect("install");
    let location = SourceLocation::parse(&std::path::PathBuf::from(directory).to_string_lossy())
        .expect("location");
    let market = PluginMarket::reading(data.path(), location);
    let manager = PluginManager::discover(&[], Some(install.path().to_owned())).expect("manager");
    let listing = market.catalog(&manager, false).await.expect("catalog");
    let linuxinfo = listing
        .packages
        .iter()
        .find(|package| package.id == "org.lovelycarve.linuxinfo")
        .expect("the index lists linuxinfo");
    let version = linuxinfo
        .latest
        .clone()
        .expect("a version for this platform");
    let download = market
        .download(&manager, "org.lovelycarve.linuxinfo", &version)
        .await
        .expect("download");
    assert_eq!(download.inspection.blocked, None);
    manager
        .install(download.archive.clone().into(), &download.sha256)
        .await
        .expect("install");
    market.release(&download.sha256).expect("release");
    let worker = manager
        .start_worker("org.lovelycarve.linuxinfo")
        .await
        .expect("the library starts and matches plugin.json");
    assert_eq!(worker.hello().descriptor.version, version);
    worker.shutdown().await.expect("shutdown");
}
