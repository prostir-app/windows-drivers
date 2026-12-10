//! Build script: the WDK settings of a UMDF driver (`wdk-build`), and bindings to
//! IddCx, which `wdk-sys` does not cover, generated with bindgen from the WDK's own
//! headers the way `wdk-sys` generates its bindings to WDF.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::PathBuf;
use std::{env, fs};

use wdk_build::{ApiSubset, BuilderExt, Config};

/// The IddCx headers and stub library the driver is built against: the newest in WDK
/// 10.0.26100. The driver still runs on IddCx 1.9 (`IddMinimumVersionRequired` in
/// `src/iddcx.rs`) and checks newer functions before calling them.
const IDDCX_VERSION: &str = "1.10";

fn main() -> Result<(), Box<dyn Error>> {
    wdk_build::configure_wdk_binary_build()?;
    let config = Config::from_env_auto()?;

    let header = config
        .include_paths()?
        .map(|dir| dir.join("iddcx").join(IDDCX_VERSION).join("IddCx.h"))
        .find(|path| path.is_file())
        .ok_or("IddCx.h of the chosen version is not in the WDK")?;
    let stub = config
        .library_paths()?
        .map(|dir| dir.join("iddcx").join(IDDCX_VERSION))
        .find(|dir| dir.join("IddCxStub.lib").is_file())
        .ok_or("IddCxStub.lib of the chosen version is not in the WDK")?;
    println!("cargo::rustc-link-search=native={}", stub.display());
    println!("cargo::rustc-link-lib=static=IddCxStub");
    println!("cargo::rerun-if-changed={}", header.display());

    let source = String::from_utf8_lossy(&fs::read(&header)?).into_owned();
    let contents = format!(
        "{}{}#define IDD_STUB\n#include <iddcx/{IDDCX_VERSION}/IddCx.h>\n",
        config.bindgen_header_contents([ApiSubset::Base, ApiSubset::Wdf])?,
        forward_typedefs(&source),
    );

    let bindings = bindgen::Builder::wdk_default(&config)?
        // The name matters: only IddCx's own items are generated (the WDF and Windows
        // ones come from `wdk-sys`), and the forward typedefs below are declared here.
        .header_contents("iddcx-input.h", &contents)
        .allowlist_file(".*iddcx.*")
        // The few types from other headers that IddCx's structures use and `wdk-sys`
        // does not have; the D3D interfaces only ever behind pointers.
        .allowlist_type("_?(DXGI_COLOR_SPACE_TYPE|DXGI_FORMAT|IDXGIDevice|IDXGIResource|OPM_.*)")
        .opaque_type("IDXGIDevice|IDXGIResource")
        .allowlist_recursively(false)
        // The driver defines it (`src/iddcx.rs`).
        .blocklist_item("IddMinimumVersionRequired")
        .generate()?;

    let out = PathBuf::from(env::var("OUT_DIR")?);
    bindings.write_to_file(out.join("iddcx.rs"))?;
    fs::write(
        out.join("iddcx_functions.rs"),
        function_table(&bindings.to_string()),
    )?;
    Ok(())
}

/// `typedef`s for IddCx's structures and enums, to put before IddCx.h.
///
/// IddCx.h is written for C++: it names its structures and enums without `struct` or
/// `enum` and gives enums an underlying type. `wdk-sys` reads the WDK as C, and our
/// bindings must use its types, so IddCx.h is read as C too, after a `typedef` for each
/// name (C allows a `typedef` of a structure defined later, and clang an enum declared
/// with its type ahead).
fn forward_typedefs(header: &str) -> String {
    let mut seen = BTreeSet::new();
    let mut out = String::new();
    for line in header.lines() {
        if let Some(rest) = line.strip_prefix("struct ") {
            let name = identifier(rest);
            if !name.is_empty() && seen.insert(name) {
                out += &format!("typedef struct {name} {name};\n");
            }
        } else if let Some(rest) = line.strip_prefix("enum ") {
            let name = identifier(rest);
            // Only `enum NAME : TYPE`, the form IddCx.h uses for all its enums.
            let underlying = rest[name.len()..].trim_start().strip_prefix(':');
            if let Some(ty) = underlying.filter(|_| !name.is_empty()) {
                let ty = identifier(ty.trim_start());
                if seen.insert(name) {
                    out += &format!("enum {name} : {ty}; typedef enum {name} {name};\n");
                }
            }
        }
    }
    out
}

fn identifier(s: &str) -> &str {
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    &s[..end]
}

/// A module for each function of IddCx's function table: its type (`Pfn`) and its
/// place in the table (`INDEX`), for `call_iddcx!` in `src/iddcx.rs`. In C these are
/// the inline functions of IddCx.h, which bindgen does not generate.
fn function_table(bindings: &str) -> String {
    let mut out = String::new();
    for line in bindings.lines() {
        let Some(name) = line
            .trim()
            .strip_prefix("pub const ")
            .and_then(|rest| rest.split_once("TableIndex:"))
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("IddCx"))
        else {
            continue;
        };
        let pfn = format!("PFN_{}", name.to_uppercase());
        // Functions without a public type are IddCx's own.
        if !bindings.contains(&format!("pub type {pfn} =")) {
            continue;
        }
        out += &format!(
            "/// `{name}` in IddCx's function table.\n\
             pub mod {name} {{\n\
             \x20   pub type Pfn = crate::iddcx::{pfn};\n\
             \x20   pub const INDEX: usize = crate::iddcx::_IDDFUNCENUM::{name}TableIndex as usize;\n\
             }}\n"
        );
    }
    out
}
