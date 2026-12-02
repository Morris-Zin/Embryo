fn main() {
    // The MSVC objects link their own C++ runtime. litehtml-sys 0.2.5 also
    // requests stdc++, so give the compatibility object that library name.
    #[cfg(feature = "litehtml")]
    {
        let src = "msvc-compat/stylesheet.cpp";
        println!("cargo:rerun-if-changed={src}");
        println!("cargo:rerun-if-env-changed=LITEHTML_SPIKE_INCLUDE");
        let include = std::env::var_os("LITEHTML_SPIKE_INCLUDE")
            .expect("build litehtml with build.sh");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .include(include)
            .file(src)
            .compile("stdc++");
    }
}
