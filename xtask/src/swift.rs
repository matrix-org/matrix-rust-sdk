use std::{
    collections::{HashMap, HashSet},
    fs::{copy, create_dir_all, remove_dir_all, remove_file, rename},
};

use camino::{Utf8Path, Utf8PathBuf};
use clap::{Args, Subcommand};
use uniffi_bindgen::bindings::{GenerateOptions, TargetLanguage, generate};
use xshell::cmd;

use crate::{Result, sh, workspace};

/// Builds the SDK for Swift as a Static Library or XCFramework.
#[derive(Args)]
pub struct SwiftArgs {
    #[clap(subcommand)]
    cmd: SwiftCommand,
}

#[derive(Subcommand)]
enum SwiftCommand {
    /// Builds the SDK for Swift as a static lib.
    BuildLibrary,

    /// Builds the SDK for Swift as an XCFramework.
    BuildFramework {
        /// Build with the release profile
        #[clap(long)]
        release: bool,

        /// Build with a custom profile, takes precedence over `--release`
        #[clap(long)]
        profile: Option<String>,

        /// Build the given target. This option can be specified multiple times
        /// to build more than one. Omitting this option will build all
        /// supported targets.
        #[clap(long)]
        target: Option<Vec<String>>,

        /// Includes the Tier 3 targets (such as watchOS) when building all
        /// supported targets. Requires a nightly toolchain with the `rust-src`
        /// component installed.
        #[clap(long)]
        tier3_targets: bool,

        /// Skip building and use the libraries already present in the target
        /// directory, such as ones built for each target on separate machines
        /// and copied back in place.
        #[clap(long)]
        prebuilt: bool,

        /// Move the generated xcframework and swift sources into the given
        /// components-folder
        #[clap(long)]
        components_path: Option<Utf8PathBuf>,

        /// The macOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        macos_deployment_target: Option<String>,

        /// The iOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        ios_deployment_target: Option<String>,

        /// The watchOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        watchos_deployment_target: Option<String>,

        /// The tvOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        tvos_deployment_target: Option<String>,
    },

    /// Builds the Crypto SDK for Swift as an XCFramework.
    BuildCryptoFramework {
        /// Build with the release profile
        #[clap(long)]
        release: bool,

        /// Build with a custom profile, takes precedence over `--release`
        #[clap(long)]
        profile: Option<String>,

        /// Build the given target. This option can be specified multiple times
        /// to build more than one. Omitting this option will build all
        /// supported targets.
        #[clap(long)]
        target: Option<Vec<String>>,

        /// The macOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        macos_deployment_target: Option<String>,

        /// The iOS deployment target to use when building the framework.
        ///
        /// Defaults to not being set, which implies that the build will use the
        /// default values provided by the Rust and Xcode toolchains.
        #[clap(long)]
        ios_deployment_target: Option<String>,
    },
}

impl SwiftArgs {
    pub fn run(self) -> Result<()> {
        let sh = sh();
        let _p = sh.push_dir(workspace::root_path()?);

        match self.cmd {
            SwiftCommand::BuildLibrary => build_library(),
            SwiftCommand::BuildFramework {
                release,
                profile,
                target: targets,
                tier3_targets,
                prebuilt,
                components_path,
                macos_deployment_target,
                ios_deployment_target,
                watchos_deployment_target,
                tvos_deployment_target,
            } => {
                // The dev profile seems to cause crashes on some platforms so
                // we default to reldbg
                // (https://github.com/matrix-org/matrix-rust-sdk/issues/4009)
                let profile =
                    profile.as_deref().unwrap_or(if release { STRIPPED_PROFILE } else { "reldbg" });
                build_xcframework(
                    profile,
                    targets,
                    tier3_targets,
                    prebuilt,
                    components_path,
                    macos_deployment_target.as_deref(),
                    ios_deployment_target.as_deref(),
                    watchos_deployment_target.as_deref(),
                    tvos_deployment_target.as_deref(),
                )
            }
            SwiftCommand::BuildCryptoFramework {
                release,
                profile,
                target: targets,
                macos_deployment_target,
                ios_deployment_target,
            } => {
                let profile = profile.as_deref().unwrap_or(if release { "release" } else { "dev" });
                build_crypto_xcframework(
                    profile,
                    targets,
                    macos_deployment_target.as_deref(),
                    ios_deployment_target.as_deref(),
                )
            }
        }
    }
}

/// A specific build target supported by the SDK.
struct Target {
    triple: &'static str,
    platform: Platform,
    status: TargetStatus,
    description: &'static str,
}

#[derive(Hash, PartialEq, Eq, Clone)]
enum TargetStatus {
    /// A tier 1 or 2 target that can be built with stable Rust.
    TopTier,
    /// A tier 3 target that requires nightly Rust and `-Zbuild-std`.
    Tier3,
}

/// The platform for which a particular target can run on.
#[derive(Hash, PartialEq, Eq, Clone)]
enum Platform {
    Macos,
    Ios,
    IosSimulator,
    Watchos,
    WatchosSimulator,
    Tvos,
    TvosSimulator,
}

impl Platform {
    /// The human-readable name of the platform.
    fn as_str(&self) -> &str {
        match self {
            Platform::Macos => "macOS",
            Platform::Ios => "iOS",
            Platform::IosSimulator => "iOS Simulator",
            Platform::Watchos => "watchOS",
            Platform::WatchosSimulator => "watchOS Simulator",
            Platform::Tvos => "tvOS",
            Platform::TvosSimulator => "tvOS Simulator",
        }
    }

    /// The name of the subfolder in which to place the library for the platform
    /// once all architectures are lipo'd together.
    fn lib_folder_name(&self) -> &str {
        match self {
            Platform::Macos => "macos",
            Platform::Ios => "ios",
            Platform::IosSimulator => "ios-simulator",
            Platform::Watchos => "watchos",
            Platform::WatchosSimulator => "watchos-simulator",
            Platform::Tvos => "tvos",
            Platform::TvosSimulator => "tvos-simulator",
        }
    }
}

/// The profile used for release builds, whose static library gets its debug
/// info stripped.
const STRIPPED_PROFILE: &str = "small-release-stripped";

fn ffi_library_name() -> String {
    let ffi_crate_cleaned = ffi_crate().replace("-", "_");
    format!("lib{ffi_crate_cleaned}.a")
}

fn ffi_crate() -> String {
    workspace::xtask_metadata()
        .expect("parsing workspace.metadata.xtask in Cargo.toml failed")
        .ffi_crate
        .unwrap_or_else(|| "matrix-sdk-ffi".to_string())
}

fn ffi_features() -> String {
    workspace::xtask_metadata()
        .expect("parsing workspace.metadata.xtask in Cargo.toml failed")
        .swift_features
        .unwrap_or_else(|| "sentry".to_string())
}

/// The base name of the Crypto FFI library.
const CRYPTO_FFI_LIBRARY_NAME: &str = "libmatrix_sdk_crypto_ffi.a";

/// Symbols the library keeps to itself, as `ld -unexported_symbols_list`
/// patterns.
///
/// The bundled SQLite is compiled into the archive as ordinary global symbols.
/// An app that also links the system `libsqlite3` (Firebase Analytics, GRDB,
/// SQLite.swift, FMDB…) then lets the linker resolve rusqlite's references from
/// whichever it sees first. With the iOS 27 SDK the system library exports
/// newer functions such as `sqlite3_set_errmsg`, so the bundled copy is
/// silently dropped and the app crashes at launch on older systems that lack
/// the symbol. Binding the references inside the archive and hiding the
/// definitions keeps SQLite private to the SDK.
const PRIVATE_SYMBOL_PATTERNS: &[&str] = &["_sqlite3_*"];

/// The list of targets supported by the SDK.
const TARGETS: &[Target] = &[
    Target {
        triple: "aarch64-apple-ios",
        platform: Platform::Ios,
        status: TargetStatus::TopTier,
        description: "iOS",
    },
    Target {
        triple: "aarch64-apple-darwin",
        platform: Platform::Macos,
        status: TargetStatus::TopTier,
        description: "macOS (Apple Silicon)",
    },
    Target {
        triple: "x86_64-apple-darwin",
        platform: Platform::Macos,
        status: TargetStatus::TopTier,
        description: "macOS (Intel)",
    },
    Target {
        triple: "aarch64-apple-ios-sim",
        platform: Platform::IosSimulator,
        status: TargetStatus::TopTier,
        description: "iOS Simulator (Apple Silicon)",
    },
    Target {
        triple: "x86_64-apple-ios",
        platform: Platform::IosSimulator,
        status: TargetStatus::TopTier,
        description: "iOS Simulator (Intel) ",
    },
    Target {
        triple: "aarch64-apple-watchos",
        platform: Platform::Watchos,
        status: TargetStatus::Tier3,
        description: "watchOS (ARM64)",
    },
    Target {
        triple: "arm64_32-apple-watchos",
        platform: Platform::Watchos,
        status: TargetStatus::Tier3,
        description: "watchOS (ARM64_32)",
    },
    Target {
        triple: "aarch64-apple-watchos-sim",
        platform: Platform::WatchosSimulator,
        status: TargetStatus::Tier3,
        description: "watchOS Simulator (ARM64)",
    },
    Target {
        triple: "x86_64-apple-watchos-sim",
        platform: Platform::WatchosSimulator,
        status: TargetStatus::Tier3,
        description: "watchOS Simulator (Intel)",
    },
    Target {
        triple: "aarch64-apple-tvos",
        platform: Platform::Tvos,
        status: TargetStatus::Tier3,
        description: "tvOS",
    },
    Target {
        triple: "aarch64-apple-tvos-sim",
        platform: Platform::TvosSimulator,
        status: TargetStatus::Tier3,
        description: "tvOS Simulator",
    },
];

fn build_library() -> Result<()> {
    println!("Running debug library build.");
    let ffi_library_name = ffi_library_name();
    let ffi_features = ffi_features();
    let ffi_crate = ffi_crate();
    let cleaned_crate_name = ffi_crate.replace('-', "_");

    let root_directory = workspace::root_path()?;
    let target_directory = workspace::target_path()?;
    let ffi_directory =
        root_directory.join(format!("bindings/apple/generated/{cleaned_crate_name}"));
    let lib_output_dir = target_directory.join("debug");

    create_dir_all(ffi_directory.as_path())?;

    let sh = sh();
    cmd!(sh, "rustup run stable cargo build -p {ffi_crate} --features {ffi_features}").run()?;

    rename(lib_output_dir.join(&ffi_library_name), ffi_directory.join(&ffi_library_name))?;
    let swift_directory = root_directory.join("bindings/apple/generated/swift");
    create_dir_all(swift_directory.as_path())?;

    generate_uniffi(&ffi_directory.join(ffi_library_name), &ffi_directory)?;

    let module_map_file = ffi_directory.join("module.modulemap");
    if module_map_file.exists() {
        remove_file(module_map_file.as_path())?;
    }

    consolidate_modulemap_files(&ffi_directory, &ffi_directory)?;
    move_files("swift", &ffi_directory, &swift_directory)?;
    update_swift_module_imports(&swift_directory)?;
    Ok(())
}

fn generate_uniffi(library_path: &Utf8Path, ffi_directory: &Utf8Path) -> Result<()> {
    generate(GenerateOptions {
        languages: vec![TargetLanguage::Swift],
        source: library_path.to_path_buf(),
        out_dir: ffi_directory.to_path_buf(),
        ..GenerateOptions::default()
    })?;
    Ok(())
}

fn build_xcframework(
    profile: &str,
    targets: Option<Vec<String>>,
    tier3_targets: bool,
    prebuilt: bool,
    components_path: Option<Utf8PathBuf>,
    macos_deployment_target: Option<&str>,
    ios_deployment_target: Option<&str>,
    watchos_deployment_target: Option<&str>,
    tvos_deployment_target: Option<&str>,
) -> Result<()> {
    let root_dir = workspace::root_path()?;
    let apple_dir = root_dir.join("bindings/apple");
    let generated_dir = apple_dir.join("generated");

    // Cleanup destination folder
    let _ = remove_dir_all(&generated_dir);
    create_dir_all(&generated_dir)?;

    let headers_dir = generated_dir.join("headers");
    // Use a subdirectory to fix conflicts with other UniFFI libraries.
    let headers_module_dir = headers_dir.join("MatrixSDKFFI");
    let swift_dir = generated_dir.join("swift");
    create_dir_all(headers_module_dir.clone())?;
    create_dir_all(swift_dir.clone())?;

    let targets = resolve_targets(targets, tier3_targets);

    let platform_build_paths = if prebuilt {
        prebuilt_targets(targets, profile)?
    } else {
        build_targets(
            targets,
            profile,
            macos_deployment_target,
            ios_deployment_target,
            watchos_deployment_target,
            tvos_deployment_target,
        )?
    };
    let libs = lipo_platform_libraries(&platform_build_paths, &generated_dir, &ffi_library_name())?;

    println!("-- Generating uniffi files");
    let uniffi_lib_path = platform_build_paths.values().next().unwrap().first().unwrap();
    generate_uniffi(uniffi_lib_path, &generated_dir)?;

    move_files("h", &generated_dir, &headers_module_dir)?;
    consolidate_modulemap_files(&generated_dir, &headers_module_dir)?;

    move_files("swift", &generated_dir, &swift_dir)?;
    update_swift_module_imports(&swift_dir)?;

    println!("-- Generating MatrixSDKFFI.xcframework framework");
    let xcframework_path = generated_dir.join("MatrixSDKFFI.xcframework");
    if xcframework_path.exists() {
        remove_dir_all(&xcframework_path)?;
    }
    let sh = sh();
    let mut cmd = cmd!(sh, "xcodebuild -create-xcframework");
    for p in libs {
        cmd = cmd.arg("-library").arg(p).arg("-headers").arg(&headers_dir)
    }
    cmd.arg("-output").arg(&xcframework_path).run()?;

    // Copy the Swift package manifest to the SDK root for local development.
    copy(apple_dir.join("Debug-Package.swift"), root_dir.join("Package.swift"))?;

    // Copy an empty package to folders we want ignored
    let ignored_package_folders = ["target"];
    for path in ignored_package_folders {
        copy(
            apple_dir.join("Debug-Empty-Package.swift"),
            root_dir.join(path).join("Package.swift"),
        )?;
    }

    // cleaning up the intermediate data
    remove_dir_all(headers_dir.as_path())?;

    if let Some(path) = components_path {
        println!("-- Copying MatrixSDKFFI.xcframework to {path}");
        let framework_target = path.join("MatrixSDKFFI.xcframework");
        let swift_target = path.join("Sources/MatrixRustSDK");
        if framework_target.exists() {
            remove_dir_all(&framework_target)?;
        }
        if swift_target.exists() {
            remove_dir_all(&swift_target)?;
        }
        create_dir_all(&framework_target)?;
        create_dir_all(&swift_target)?;

        let copy_options = fs_extra::dir::CopyOptions { content_only: true, ..Default::default() };

        fs_extra::dir::copy(&xcframework_path, &framework_target, &copy_options)?;
        fs_extra::dir::copy(&swift_dir, &swift_target, &copy_options)?;
    }

    println!("-- All done and hunky dory. Enjoy!");

    Ok(())
}

fn build_crypto_xcframework(
    profile: &str,
    targets: Option<Vec<String>>,
    macos_deployment_target: Option<&str>,
    ios_deployment_target: Option<&str>,
) -> Result<()> {
    let root_dir = workspace::root_path()?;
    let generated_dir = root_dir.join("generated");

    // Cleanup destination folder
    let _ = remove_dir_all(&generated_dir);
    create_dir_all(&generated_dir)?;

    let headers_dir = generated_dir.join("headers");
    let swift_dir = generated_dir.join("Sources");
    create_dir_all(&headers_dir)?;
    create_dir_all(&swift_dir)?;

    let targets = resolve_targets(targets, false);
    let platform_build_paths =
        build_crypto_targets(targets, profile, macos_deployment_target, ios_deployment_target)?;
    let libs =
        lipo_platform_libraries(&platform_build_paths, &generated_dir, CRYPTO_FFI_LIBRARY_NAME)?;

    println!("-- Generating uniffi files");
    let uniffi_lib_path = platform_build_paths.values().next().unwrap().first().unwrap();
    generate_uniffi(uniffi_lib_path, &generated_dir)?;

    move_files("h", &generated_dir, &headers_dir)?;
    merge_modulemap_files(&generated_dir, &headers_dir)?;
    move_files("swift", &generated_dir, &swift_dir)?;

    println!("-- Generating MatrixSDKCryptoFFI.xcframework framework");
    let xcframework_path = generated_dir.join("MatrixSDKCryptoFFI.xcframework");
    if xcframework_path.exists() {
        remove_dir_all(&xcframework_path)?;
    }

    let sh = sh();
    let mut cmd = cmd!(sh, "xcodebuild -create-xcframework");
    for p in libs {
        cmd = cmd.arg("-library").arg(p).arg("-headers").arg(&headers_dir);
    }
    cmd.arg("-output").arg(&xcframework_path).run()?;

    // Clean up intermediate files
    remove_dir_all(&headers_dir)?;
    let lipo_dir = generated_dir.join("lipo");
    if lipo_dir.exists() {
        remove_dir_all(&lipo_dir)?;
    }

    // Zip up framework, sources and LICENSE, ready to be uploaded to GitHub
    // Releases and used by MatrixSDKCrypto.podspec
    let license_copy = generated_dir.join("LICENSE");
    copy(root_dir.join("LICENSE"), &license_copy)?;
    {
        let _dir = sh.push_dir(&generated_dir);
        cmd!(sh, "zip -r MatrixSDKCryptoFFI.zip MatrixSDKCryptoFFI.xcframework Sources LICENSE")
            .run()?;
    }
    remove_file(license_copy)?;

    println!("-- All done and hunky dory. Enjoy!");

    Ok(())
}

/// Resolves the requested target triples into [`Target`] definitions.
fn resolve_targets(targets: Option<Vec<String>>, tier3_targets: bool) -> Vec<&'static Target> {
    if let Some(triples) = targets {
        triples
            .iter()
            .map(|t| {
                TARGETS.iter().find(|target| target.triple == *t).expect("Invalid target specified")
            })
            .collect()
    } else if tier3_targets {
        TARGETS.iter().collect()
    } else {
        TARGETS.iter().filter(|target| target.status == TargetStatus::TopTier).collect()
    }
}

/// Builds the Crypto SDK for the specified targets and profile.
fn build_crypto_targets(
    targets: Vec<&Target>,
    profile: &str,
    macos_deployment_target: Option<&str>,
    ios_deployment_target: Option<&str>,
) -> Result<HashMap<Platform, Vec<Utf8PathBuf>>> {
    let sh = sh();

    let _env_guard1 =
        macos_deployment_target.map(|target| sh.push_env("MACOSX_DEPLOYMENT_TARGET", target));
    let _env_guard2 =
        ios_deployment_target.map(|target| sh.push_env("IPHONEOS_DEPLOYMENT_TARGET", target));

    for target in &targets {
        let triple = target.triple;

        println!("-- Building for {}", target.description);
        if target.status == TargetStatus::TopTier {
            cmd!(sh, "rustup run stable cargo rustc -p matrix-sdk-crypto-ffi --lib --crate-type staticlib --target {triple} --profile {profile}")
                .run()?;
        } else {
            cmd!(sh, "rustup run nightly cargo rustc -p matrix-sdk-crypto-ffi --lib --crate-type staticlib -Zbuild-std --target {triple} --profile {profile}")
                .run()?;
        }
    }

    let mut platform_build_paths = HashMap::new();
    for target in targets {
        let path = build_path_for_target(target, profile, CRYPTO_FFI_LIBRARY_NAME)?;
        platform_build_paths.entry(target.platform.clone()).or_insert_with(Vec::new).push(path);
    }

    Ok(platform_build_paths)
}

/// Builds the SDK for the specified targets and profile.
fn build_targets(
    targets: Vec<&Target>,
    profile: &str,
    macos_deployment_target: Option<&str>,
    ios_deployment_target: Option<&str>,
    watchos_deployment_target: Option<&str>,
    tvos_deployment_target: Option<&str>,
) -> Result<HashMap<Platform, Vec<Utf8PathBuf>>> {
    let sh = sh();

    let crate_name = ffi_crate();

    // Note: `push_env` stores environment variables and returns a RAII guard
    // that will restore the environment variable to its previous value when
    // dropped.
    let _env_guard1 =
        sh.push_env("CARGO_TARGET_AARCH64_APPLE_IOS_RUSTFLAGS", "-Clinker=/usr/bin/clang");
    let _env_guard2 = sh.push_env("AARCH64_APPLE_IOS_CC", "/usr/bin/clang");
    let _env_guard3 =
        macos_deployment_target.map(|target| sh.push_env("MACOSX_DEPLOYMENT_TARGET", target));
    let _env_guard4 =
        ios_deployment_target.map(|target| sh.push_env("IPHONEOS_DEPLOYMENT_TARGET", target));
    let _env_guard5 =
        watchos_deployment_target.map(|target| sh.push_env("WATCHOS_DEPLOYMENT_TARGET", target));
    let _env_guard6 =
        tvos_deployment_target.map(|target| sh.push_env("TVOS_DEPLOYMENT_TARGET", target));

    // `cargo build` would also produce the `lib` crate type, which silently
    // disables the profile's LTO. `cargo rustc` restricts the output to the
    // static library, but only accepts one target per invocation.
    let ffi_features = ffi_features();
    for target in &targets {
        let triple = target.triple;

        println!("-- Building for {}", target.description);
        if target.status == TargetStatus::TopTier {
            cmd!(sh, "rustup run stable cargo rustc -p {crate_name} --crate-type staticlib --target {triple} --profile {profile} --features {ffi_features}")
                .run()?;
        } else {
            cmd!(sh, "rustup run nightly cargo rustc -p {crate_name} --crate-type staticlib -Zbuild-std --target {triple} --profile {profile} --features {ffi_features}")
                .run()?;
        }
    }

    // a hashmap of platform to array, where each array contains all the paths
    // for that platform.
    let ffi_library_name = ffi_library_name();
    let mut platform_build_paths = HashMap::new();
    for target in targets {
        let path = build_path_for_target(target, profile, &ffi_library_name)?;
        let strip_debug_info = profile == STRIPPED_PROFILE;
        localize_private_symbols(&path, target, strip_debug_info)?;
        let paths = platform_build_paths.entry(target.platform.clone()).or_insert_with(Vec::new);
        paths.push(path);
    }

    Ok(platform_build_paths)
}

/// The libraries previously built by [`build_targets`] for the specified
/// targets and profile.
fn prebuilt_targets(
    targets: Vec<&Target>,
    profile: &str,
) -> Result<HashMap<Platform, Vec<Utf8PathBuf>>> {
    let ffi_library_name = ffi_library_name();
    let mut platform_build_paths = HashMap::new();
    for target in targets {
        let path = build_path_for_target(target, profile, &ffi_library_name)?;
        if !path.exists() {
            return Err(format!("no prebuilt library for {} at {path}", target.description).into());
        }
        platform_build_paths.entry(target.platform.clone()).or_insert_with(Vec::new).push(path);
    }
    Ok(platform_build_paths)
}

/// Rewrites the static library so that the symbols matching
/// [`PRIVATE_SYMBOL_PATTERNS`] are resolved inside it and no longer exported.
///
/// `ld -r` merges the objects that use those symbols into one relocatable
/// object, binding their references, and the unexported list turns the matching
/// definitions into local symbols. That object and the untouched rest of the
/// archive are wrapped back up under the original name.
///
/// `ld -r` doesn't carry the merged objects' DWARF over, only a debug map
/// pointing at them. With `strip_debug_info` set, that debug map is left out of
/// the merged object, as Cargo's `strip = "debuginfo"` never reaches a static
/// library since nothing links it. Otherwise the extracted objects are kept so
/// that `dsymutil` and debuggers can still find the debug info on this machine.
fn localize_private_symbols(
    library: &Utf8Path,
    target: &Target,
    strip_debug_info: bool,
) -> Result<()> {
    let sh = sh();
    let crate_name = ffi_crate();
    let directory = library.parent().expect("the library lives in a directory");
    let symbols_list = directory.join("private_symbols.txt");
    let merged_object = directory.join(format!("lib{crate_name}_merged.o"));
    let objects_directory = directory.join("objects");
    let remainder = directory.join(format!("lib{crate_name}_remainder.a"));

    std::fs::write(&symbols_list, PRIVATE_SYMBOL_PATTERNS.join("\n") + "\n")?;

    // Everything belonging to a crate that touches the private symbols has to
    // be merged: a crate's codegen units share hidden symbols, which can't bind
    // across the merge. Every other object is left alone, keeping the
    // subsections that let consumers dead strip the library function by
    // function when they link it statically.
    let crates = private_symbol_crates(library)?;
    let all_members = cmd!(sh, "ar t {library}").read()?;
    let members: Vec<String> = all_members
        .lines()
        .filter(|member| crates.contains(crate_of(member)))
        .map(ToOwned::to_owned)
        .collect();

    if members.is_empty() {
        return Err(
            format!("found no object using {PRIVATE_SYMBOL_PATTERNS:?} in {library}").into()
        );
    }

    let _ = remove_dir_all(&objects_directory);
    create_dir_all(&objects_directory)?;
    {
        let _directory = sh.push_dir(&objects_directory);
        cmd!(sh, "ar x {library}").args(&members).quiet().run()?;
    }
    let objects: Vec<Utf8PathBuf> =
        members.iter().map(|member| objects_directory.join(member)).collect();
    if let Some(missing) = objects.iter().find(|object| !object.exists()) {
        // `ar` skips members that share a name with an earlier one.
        return Err(format!("{missing} was not extracted from {library}").into());
    }

    copy(library, &remainder)?;
    cmd!(sh, "ar d {remainder}").args(&members).quiet().run()?;

    println!(
        "-- Localizing private symbols for {} ({} of {} objects)",
        target.description,
        members.len(),
        all_members.lines().count()
    );
    // Drop the debug map while merging rather than stripping the library
    // afterwards as `strip` corrupts aws-lc's assembly objects.
    let strip_flag = strip_debug_info.then_some("-S");
    cmd!(sh, "ld -r -unexported_symbols_list {symbols_list} {strip_flag...} -o {merged_object}")
        .args(&objects)
        .quiet()
        .run()?;
    remove_file(library)?;
    // Plenty of the objects carry no symbols; that's not worth a warning each.
    cmd!(sh, "libtool -static -no_warning_for_no_symbols -o {library} {merged_object} {remainder}")
        .run()?;
    if strip_debug_info {
        remove_dir_all(&objects_directory)?;
    }

    remove_file(merged_object)?;
    remove_file(remainder)?;
    remove_file(symbols_list)?;
    Ok(())
}

/// The crates owning an object that defines or references one of the private
/// symbols.
fn private_symbol_crates(library: &Utf8Path) -> Result<HashSet<String>> {
    let sh = sh();
    let prefix = format!("{library}:");
    // `nm` is noisy about the objects it has nothing to say about: it warns and
    // exits non-zero for those carrying no symbols, and errors on the ones
    // built by a newer LLVM than Xcode's, all of them runtime crates that can't
    // be using the private symbols anyway.
    let symbols = cmd!(sh, "nm -A -g {library}").ignore_status().ignore_stderr().read()?;

    Ok(symbols
        .lines()
        .filter(|line| {
            line.split_whitespace().next_back().is_some_and(|symbol| {
                PRIVATE_SYMBOL_PATTERNS
                    .iter()
                    .any(|pattern| symbol.starts_with(pattern.trim_end_matches('*')))
            })
        })
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter_map(|line| line.split(':').next())
        .map(|member| crate_of(member).to_owned())
        .collect())
}

/// The crate an object file belongs to, or its own name for the objects that
/// don't come from one, such as the bundled SQLite.
fn crate_of(member: &str) -> &str {
    member
        .split_once('-')
        .filter(|(_, rest)| {
            rest.len() > 16
                && rest.as_bytes()[16] == b'.'
                && rest[..16].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map_or(member, |(name, _)| name)
}

/// The path of the built library for a specific target and profile.
fn build_path_for_target(
    target: &Target,
    profile: &str,
    library_name: &str,
) -> Result<Utf8PathBuf> {
    // The builtin dev profile has its files stored under target/debug, all
    // other targets have matching directory names
    let profile_dir_name = if profile == "dev" { "debug" } else { profile };
    Ok(workspace::target_path()?.join(target.triple).join(profile_dir_name).join(library_name))
}

/// Lipo's together the libraries for each platform into a single library.
fn lipo_platform_libraries(
    platform_build_paths: &HashMap<Platform, Vec<Utf8PathBuf>>,
    generated_dir: &Utf8Path,
    library_name: &str,
) -> Result<Vec<Utf8PathBuf>> {
    let mut libs = Vec::new();
    let sh = sh();
    for platform in platform_build_paths.keys() {
        let paths = platform_build_paths.get(platform).unwrap();

        if paths.len() == 1 {
            libs.push(paths[0].clone());
            continue;
        }

        let output_folder = generated_dir.join("lipo").join(platform.lib_folder_name());
        create_dir_all(&output_folder)?;

        let output_path = output_folder.join(library_name);
        let mut cmd = cmd!(sh, "lipo -create");
        for path in paths {
            cmd = cmd.arg(path);
        }
        cmd = cmd.arg("-output").arg(&output_path);

        println!("-- Running Lipo for {}", platform.as_str());
        cmd.run()?;

        libs.push(output_path);
    }
    Ok(libs)
}

/// Moves all files of the specified file extension from one directory into
/// another.
fn move_files(extension: &str, source: &Utf8Path, destination: &Utf8Path) -> Result<()> {
    for entry in source.read_dir_utf8()? {
        let entry = entry?;

        if entry.file_type()?.is_file() {
            let path = entry.path();
            if path.extension() == Some(extension) {
                let file_name = path.file_name().expect("Failed to get file name");
                rename(path, destination.join(file_name)).expect("Failed to move swift file");
            }
        }
    }
    Ok(())
}

/// Updates all the swift files in the given directory to import the same module
/// that gets defined by the `consolidate_modulemap_files` function.
fn update_swift_module_imports(directory: &Utf8Path) -> Result<()> {
    let regex = regex::Regex::new(r"#if canImport\(\w+FFI\)\nimport \w+FFI\n#endif")?;

    for entry in directory.read_dir_utf8()? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let path = entry.path();
            if path.extension() == Some("swift") {
                let contents = std::fs::read_to_string(path)?;
                let new_contents = regex.replace_all(
                    &contents,
                    "#if canImport(MatrixSDKFFI)\nimport MatrixSDKFFI\n#endif",
                );
                if new_contents != contents {
                    std::fs::write(path, new_contents.as_ref())?;
                }
            }
        }
    }

    Ok(())
}

/// Consolidates the modulemap files found in the source directory into a single
/// `module.modulemap` file in the destination directory.
///
/// The first modulemap file found is used as the base and all `header`
/// directives from the remaining modulemap files are spliced in after the
/// base's own header line. All other content in the base (e.g. `export *`,
/// `use` directives, and any future additions) is preserved verbatim.
fn consolidate_modulemap_files(source: &Utf8Path, destination: &Utf8Path) -> Result<()> {
    let mut base_contents: Option<String> = None;
    let mut extra_headers: Vec<String> = Vec::new();

    for entry in source.read_dir_utf8()? {
        let entry = entry?;

        if entry.file_type()?.is_file() {
            let path = entry.path();

            if path.extension() == Some("modulemap") {
                let contents = std::fs::read_to_string(path)?;

                if base_contents.is_none() {
                    base_contents = Some(contents);
                } else {
                    for line in contents.lines() {
                        let line = line.trim().to_owned();

                        if line.starts_with("header ") && !extra_headers.contains(&line) {
                            extra_headers.push(line);
                        }
                    }
                }

                remove_file(path)?;
            }
        }
    }

    let base = base_contents.expect("No modulemap files found");

    // Rebuild the base line-by-line, renaming the module to MatrixSDKFFI and
    // inserting the extra headers immediately after the base's own header line.
    let mut lines: Vec<String> = Vec::new();
    let mut last_header_position: Option<usize> = None;

    for line in base.lines() {
        let line = line.trim();

        if line.starts_with("module ") {
            lines.push("module MatrixSDKFFI {".to_owned());
        } else {
            if line.trim().starts_with("header ") {
                last_header_position = Some(lines.len());
            }

            lines.push(line.to_owned());
        }
    }

    if let Some(last_header_position) = last_header_position {
        lines.splice(last_header_position + 1..last_header_position + 1, extra_headers);
    }

    let modulemap = lines.join("\n") + "\n";
    std::fs::write(destination.join("module.modulemap"), modulemap)?;
    Ok(())
}

/// Merges all `*.modulemap` files in the source directory into a single
/// `module.modulemap` file in the destination directory without renaming their
/// modules.
fn merge_modulemap_files(source: &Utf8Path, destination: &Utf8Path) -> Result<()> {
    let mut modulemap_paths = Vec::new();

    for entry in source.read_dir_utf8()? {
        let entry = entry?;

        if entry.file_type()?.is_file() {
            let path = entry.path();
            if path.extension() == Some("modulemap") {
                modulemap_paths.push(path.to_path_buf());
            }
        }
    }

    modulemap_paths.sort();

    let mut merged = String::new();
    for path in modulemap_paths {
        merged.push_str(&std::fs::read_to_string(&path)?);
        merged.push('\n');
        remove_file(path)?;
    }

    std::fs::write(destination.join("module.modulemap"), merged)?;
    Ok(())
}
