# Build

```sh
source scripts/env.sh
cargo build --workspace --release --locked
./scripts/package-macos.sh
open "dist/Peripheral Configurator.app"
```

Install/update to `~/Applications`:

```sh
./scripts/install-macos.sh
```
