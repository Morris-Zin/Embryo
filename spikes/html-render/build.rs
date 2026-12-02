fn main() {
    // litehtml-sys 0.2.5 unconditionally asks the linker for `stdc++` on every
    // non-macOS target, which does not exist under MSVC. Provide an empty
    // library of that name so the MSVC C++ runtime (linked by cc) is used.
    #[cfg(feature = "litehtml")]
    {
        let out = std::env::var("OUT_DIR").unwrap();
        let stub = std::path::Path::new(&out).join("stdcxx_stub.c");
        std::fs::write(&stub, "int khitmee_stdcxx_stub;\n").unwrap();
        cc::Build::new().file(&stub).compile("stdc++");
    }
}
