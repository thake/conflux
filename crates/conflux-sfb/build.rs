fn main() {
    for lib in ["nice", "gobject-2.0", "glib-2.0"] {
        if let Err(err) = pkg_config::Config::new().cargo_metadata(true).probe(lib) {
            println!(
                "cargo:warning=pkg-config probe for `{lib}` failed ({err}); falling back to bare -l{lib}"
            );
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
