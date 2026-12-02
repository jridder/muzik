fn main() {
    // libVLC 4 (master). The bindings in src/bindings.rs were generated from
    // its headers by scripts/gen-vlc-bindings.sh.
    if let Err(e) = pkg_config::Config::new().atleast_version("4.0.0").probe("libvlc") {
        panic!("libVLC 4 not found ({e}). Build it with scripts/build-vlc.sh and run cargo via scripts/sdk.sh.");
    }
}
