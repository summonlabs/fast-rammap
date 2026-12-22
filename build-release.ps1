# Builds the program to give to others. It is the same program that `cargo build --release` makes,
# but without the names of folders on this PC, which Rust otherwise writes into the .exe.
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$flags = @(
    '-C', 'target-feature=+crt-static'
    "--remap-path-prefix=$cargo=cargo"
    "--remap-path-prefix=$(rustc --print sysroot)=rust"
)
$before = $env:CARGO_ENCODED_RUSTFLAGS
try {
    # Cargo expects this character between flags, so that paths can hold spaces.
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1F
    cargo build --release --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') @args
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $before
}
