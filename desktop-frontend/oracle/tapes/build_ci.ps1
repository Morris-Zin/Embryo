$ErrorActionPreference = 'Stop'
rustup default 1.100.1-x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Could not select the Windows Rust toolchain.' }
$openssl = Join-Path $env:ProgramFiles OpenSSL
if (Test-Path -LiteralPath "$openssl/include/openssl/ssl.h") {
    $env:OPENSSL_DIR = $openssl
    $env:OPENSSL_INCLUDE_DIR = "$openssl/include"
    $env:OPENSSL_LIB_DIR = if (Test-Path -LiteralPath "$openssl/lib/VC/x64/MD/libcrypto.lib") {
        "$openssl/lib/VC/x64/MD"
    } else { "$openssl/lib" }
    "$openssl/bin" >> $env:GITHUB_PATH
}
./cargo-msvc.cmd cargo build --locked --profile dev -p khitmee-desktop
if ($LASTEXITCODE -ne 0) { throw 'Could not build the Windows replay executable.' }
