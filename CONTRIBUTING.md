# Contributing

Prostir's drivers follow Prostir's rules: read [CONTRIBUTING.md in the Prostir repository](https://github.com/prostir-app/prostir/blob/main/CONTRIBUTING.md) first. In short: understand every line you change, say how you used AI tools, and open pull requests against `main` here.

What differs here:

- A driver change follows the agreed design ([`design/windows-driver.md`](https://github.com/prostir-app/prostir/blob/dev/0.2.0/design/windows-driver.md)); if they disagree, ask in the issue first.
- The interface crate (`interface/`) is shared with the Prostir program: fields are only appended, as its documentation says.
- Before a pull request: `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` on any OS; on Windows also `cargo build --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`. CI runs the same.
