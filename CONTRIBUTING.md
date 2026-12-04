# Contributing to Pylon

## Set up

You need stable Rust, Bun, and the libraries that SAML signature
verification links: libxml2 and libxmlsec1 1.3 or newer (1.2 declares
`xmlSecSize` as `unsigned int`; the bindings expect `size_t`).

```sh
# Debian / Ubuntu
sudo apt-get install -y libxml2-dev libxmlsec1-dev libxmlsec1-openssl libclang-dev clang
# macOS
brew install libxmlsec1 libxml2 pkg-config
```

On Windows, install the libraries with vcpkg and point the build at them:

```powershell
vcpkg install xmlsec:x64-windows-static-md
$env:VCPKG_ROOT = "C:\path\to\vcpkg"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
```

Then:

```sh
bun install
cargo build
cargo install --path crates/cli   # puts `pylon` on your PATH
```

## Before you open a PR

CI runs every check in `.github/workflows/ci.yml`. To run the main ones
locally:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
bun run check
(cd packages/sync && bun test)   # likewise packages/react, realtime, cli
node tools/check-agent-docs.mjs
```

Add a test that fails without your change. Keep a PR to one change.

## Judgment calls CI does not make

- Server code paths return `Result` instead of panicking. `.unwrap()` is fine
  in tests and CLI entry points.
- Comments say why, and describe the code as it is now. Put history in the
  commit message.

## Security issues

Email security@pylonsync.com instead of opening an issue. See `SECURITY.md`.

## License

Contributions are licensed under the project license in `LICENSE.md`.
