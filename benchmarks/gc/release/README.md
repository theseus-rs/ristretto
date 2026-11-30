# Check Coordinated Packaged Features

The external consumer checker packages publishable workspace members, extracts their `.crate` archives, patches them together at their package versions, and builds an external consumer with `--no-default-features` plus each explicitly requested feature set:

```sh
export CARGO_BUILD_JOBS=1
export CARGO_TARGET_DIR="$PWD/../packaged-feature-target"
python3 .github/scripts/check-packaged-features.py \
  ristretto_gc \
  ristretto_vm/execution-profile ristretto_vm/experimental-reference-dispatch \
  ristretto_jit/experimental-reference-dispatch
rustup target add wasm32-wasip2
python3 .github/scripts/check-packaged-features.py --target wasm32-wasip2 \
  ristretto_vm/execution-profile
```

Both native and WASI consumers verify that `ristretto_classloader` and `ristretto_vm` resolve strictly to the packaged `ristretto_gc` archive.
