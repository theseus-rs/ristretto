# Ristretto jdb

[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_jdb.svg)](https://crates.io/crates/ristretto_jdb)
[![License](https://img.shields.io/crates/l/ristretto_jdb)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

`ristretto_jdb` provides a pure-Rust, Java compliant JDWP debugger library and an
OpenJDK-compatible `jdb` command-line debugger for attaching to, listening for, and launching
JDWP-enabled Java Virtual Machines.

## CLI

```shell
cargo install ristretto_jdb
jdb -attach localhost:5005
jdb -listen 5005
jdb -listenany
jdb -classpath build/classes -sourcepath src com.example.Main arg1 arg2
```

Supports OpenJDK-compatible `jdb` command-line options (`-attach`, `-listen`, `-listenany`,
`-launch`, `-listconnectors`, `-connect`, `-sourcepath`, `-classpath`/`-cp`, `-D`, `-X`, `-v`,
`-R`, `-dbgtrace`, `-trackallthreads`, `-tclient`, `-tserver`, `-version`, `-help`) and interactive
debugging commands (`stop at`/`in`, `clear`, `run`, `cont`, `step`, `step up`, `stepi`, `next`,
`pop`, `reenter`, `threads`, `thread`, `threadgroups`, `where`, `wherei`, `up`, `down`, `locals`,
`print`, `dump`, `eval`, `set`, `classes`, `class`, `methods`, `fields`, `list`, `watch`, `catch`,
`trace`, `exclude`, `redefine`, `monitor`, `read`, and more).

## Library

```rust,no_run
use ristretto_jdb::{DebugSession, JdwpClient, SocketTransport};

let transport = SocketTransport::attach("127.0.0.1:5005")?;
let client = JdwpClient::connect(Box::new(transport))?;
let version = client.vm_version()?;
println!("Connected to {} ({})", version.vm_name, version.vm_version);

let mut session = DebugSession::new(client);
session.set_breakpoint_at_line("com.example.Main", 12)?;
# Ok::<(), ristretto_jdb::Error>(())
```
