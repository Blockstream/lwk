
## Bindings

Bindings are generated with [Mozilla UniFFI](https://mozilla.github.io/uniffi-rs/)
for Kotlin, Swift and Python. This repository also builds and tests bindings
from third-party generators for Kotlin Multiplatform, Go, C++ and C#. Ruby and
Dart bindings are not generated or tested here.

There is an architectural refactor already planned for the crates the bindings are created on, this initial version is for experimentation only,
expect **breaking changes** in the API

Most of the rust types in this crate are wrappers on types in [`lwk_wollet`] and [`lwk_signer`] which satisfy uniffi requirements such as:
* Methods on types support only `&self`, thus if the inner type needs mutability, it is usually enclosed in a [`std::sync::Mutex`].
* Returned values must be wrapped in [`std::sync::Arc`] so that there aren't issue in memory management.

## Host & Requirements

Build supported on Mac and Linux.

The repository `.envrc` enters the Nix flake development shell; it does not
source `context/env.sh`. The flake provides the development tools and service
executable variables used by the bindings workflows. `context/env.sh` is a
separate, legacy setup for locally downloaded binaries and must be sourced
explicitly with `. ./context/env.sh` when that setup is used.

For android build you need the NDK greater than r23 in `${PROJECT_DIR}/bin/android-ndk`, if you already have it elsewhere just symlink your path.

Building bindings requires launching commands with many arguments, [just](https://github.com/casey/just) tool is used for that.
It's a simple make-like tool, you can either install the tool or copy-paste the shell commands inside it.

## Python

### Examples

* [List transactions](./tests/bindings/list_transactions.py) of a wpkh/slip77 wallet
* [Send transaction](./tests/bindings/send_transaction.py) of a wpkh/slip77 wallet in a regtest environment
* [Send asset](./tests/bindings/send_asset.py) of a wpkh/slip77 wallet in a regtest environment
* [Issue asset](./tests/bindings/issue_asset.py) Issues an asset
* [Custom store](./tests/bindings/custom_store.py) shows how the caller can persist wallet updates
* AMP0 [setup](./tests/bindings/amp0-setup.py) and [daily operations](./tests/bindings/amp0-daily-ops.py)
* [Manual coin selection](./tests/bindings/manual_coin_selection.py) Manually selects the wallet utxos to use in the transaction
* [Pset details](./tests/bindings/pset_details.py) Inspects the details of a PSET, such as the net balance for the wallet
* [Multisig](./tests/bindings/multisig.py) Creates a multisig wallet
* [AMP2](./tests/bindings/amp2.py) Creates an AMP2 wallet
* [External unblind](./tests/bindings/external_unblind.py) Add an external (not belonging to the wallet) unblinded output to a PSET

### Build Python wheel

First, create a virtual env, skip the step if you already created it.

```shell
cd lwk/lwk_bindings
virtualenv venv
source venv/bin/activate
pip install maturin maturin[patchelf] uniffi-bindgen==0.31.0
```

Then build the wheel

```shell
cd lwk/lwk_bindings
maturin develop
```

Try it (note there is still an issue in how we import the package when using the wheel):

```python
import lwk
str(lwk.Network.mainnet())
```

### Publish Python wheel

Download 4 artifacts from github CI:

- windows
- linux
- mac arm64
- mac x86_64

```sh
$ twine upload *.whl
```

### Test

```shell
cargo test -p lwk_bindings --features foreign_bindings,test_env --test bindings -- py
```

Live environment

```shell
just python-env-bindings
```

## Kotlin Multiplatform

### Example

* [List transactions](./tests/bindings/list_transactions.kts) of a wpkh/slip77 wallet

### Build

Build the Kotlin Multiplatform bindings (Android, iOS, iOS Simulator and JVM) and generate the shared Kotlin sources:

```shell
just kotlin-multiplatform
```

### Android wallet sample

The `android_bindings` Gradle project includes a minimal Android wallet app
with Liquid Mainnet wallet creation/recovery, a receive address, balance
sync, transaction history, and LBTC sending with an on-device review and
confirmation step. After building the bindings above, build and install the
app with:

```shell
cd lwk_bindings/android_bindings
./gradlew :app:installDebug
```

The sample encrypts the recovery phrase with Android Keystore and disables
Android backup. It is an example, not an audited production wallet: it does
not support sending issued assets, biometric authorization, or an independent
security review. Mainnet funds are real.

The JVM artifact bundles the native library for macOS, Linux and Windows, each on x86_64 and arm64.
They are built on macOS: the Linux libraries are cross compiled with [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild),
which requires zig, and the Windows libraries with [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```shell
brew install just zig
```

On first use cargo-xwin downloads the MSVC CRT and the Windows SDK (about 1.1 GB, cached in `~/Library/Caches/cargo-xwin`).
Building the Windows libraries accepts their [license](https://go.microsoft.com/fwlink/?LinkId=2086102).

### JVM

JNA loads the native library with `System::load`, a restricted method: on Java 24 or later it prints a warning unless the application runs with `--enable-native-access=ALL-UNNAMED`.

## Swift

### Example

* [List transactions](./tests/bindings/list_transactions.swift) of a wpkh/slip77 wallet

## C++

### Example

* [List transactions](./tests/bindings/list_transactions.cpp) of a wpkh/slip77 wallet

### Build

Install uniffi-bindgen-cpp:

```shell
cargo install --locked uniffi-bindgen-cpp --git https://github.com/NordSecurity/uniffi-bindgen-cpp --tag v0.10.0+v0.31.0
```

Build the bindings and generate the shared C++ sources:

```shell
cargo build --release -p lwk_bindings
mkdir cpp
cp target/release/liblwk.so cpp/
uniffi-bindgen-cpp --library cpp/liblwk.so --out-dir cpp
```

Import resources to your project:

* LWK library (liblwk.so/dll/dylib)
* lwk.hpp
* lwk.cpp

Include `lwk.cpp` in source files of your project and link LWK library in project build.

### CI

C++ bindings are generated in CI artifacts:

* LWK library in `bindings_<platfrom>` (for ex. `bindings-x86_64-unknown-linux-gnu`)
* Source and header files `bindings_interface_cpp`

## Go

### Example

* [List transactions](./go/list_transactions.go) of a wpkh/slip77 wallet

### Build

Check that Go is installed
```shell
go version
```

Build (this installs uniffi-bindgen-go):
```shell
just go-build-bindings
```
This installs uniffi-bindgen-go, generates `lwk.go` and `lwk.h`.

Run Go tests:
```shell
just go-test-bindings
```

## Reproducible build

Release builds of `liblwk.so` and `liblwk.a` (`cargo build --locked --release -p lwk_bindings`
from the repository root, so that `.cargo/config.toml` applies) are deterministic.
CI checks it on every pipeline by building twice from scratch, in two separate jobs, and
comparing the artifact hashes. To run the same steps locally (Linux only):

```shell
just build-reproducible target/reproducible-check/1
just build-reproducible target/reproducible-check/2
just compare-reproducible target/reproducible-check/1 target/reproducible-check/2
```

Both builds use the same checkout path, `CARGO_HOME` and toolchain, so the check does not
cover builds made in a different directory or environment.

## Guidelines

If you're changing the interface, adding a new object, method or function, follow our [guidelines](AGENTS.md).
