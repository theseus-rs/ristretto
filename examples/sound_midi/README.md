# Sound MIDI Example

Demonstrates playing a standard MIDI (`.mid`) file from Java using `javax.sound.midi` inside an
embedded [`ristretto_vm`](../../ristretto_vm) instance.

## What It Demonstrates

- Enabling the `java.desktop` JPMS module on an embedded VM with
  `ConfigurationBuilder::add_module("java.desktop")`
- Passing command-line arguments (the path to `entertainer.mid`) to `VM::invoke_main`
- Exercising Ristretto's `javax.sound.midi` intrinsics (`MidiSystem`, `Sequence`, `Sequencer`,
  `MidiDevice`, and `Receiver`)

## Files

- [`src/main.rs`](src/main.rs) — Configures the embedded JVM with `java.desktop` and invokes
  `PlayMidi` with `entertainer.mid`
- [`PlayMidi.java`](PlayMidi.java) — Java program that loads a MIDI sequence, discovers an openable
  MIDI output device, routes the sequencer transmitter to it, and plays until completion
- [`PlayMidi.class`](PlayMidi.class) — Precompiled Java 25 class file loaded from the package
  directory
- [`classes/PlayMidi.class`](classes/PlayMidi.class) — Additional compiled class copy under
  `classes/`
- [`entertainer.mid`](entertainer.mid) — Sample MIDI file ("The Entertainer" by Scott Joplin)

## Running the Example

From the workspace root:

```shell
cargo run -p sound_midi
```

Or from this directory:

```shell
cd examples/sound_midi
cargo run
```

If you modify [`PlayMidi.java`](PlayMidi.java), recompile it with `javac` (or `ristretto_javac`)
before running:

```shell
javac examples/sound_midi/PlayMidi.java
```

## Expected Output

Output varies depending on the MIDI devices available on your system:

```text
Playing: entertainer.mid
Step 1: Getting sequence...
Step 2: Got sequence, duration = ... microseconds
Step 3: Getting sequencer...
Step 4: Opening sequencer...
Step 5: Finding MIDI output device...
  Found <N> MIDI device(s)
  Device: ...
  -> Using: ...
Step 6: Setting sequence...
Step 7: Starting playback...
Playback complete.
```

If no MIDI output receiver is available, `PlayMidi` logs
`No MIDI output device found, playing without output` and still runs the sequencer to completion.

## Notes

- Requires `ristretto_vm`'s `audio` Cargo feature (enabled by default).
- On macOS, Ristretto exposes the built-in Core Audio DLS synthesizer as a MIDI output device. On
  Linux and Windows, audible playback requires a configured system MIDI synthesizer or output port.

## Media Attribution (`entertainer.mid`)

The `entertainer.mid` file is from the
[Mutopia Project](https://www.mutopiaproject.org/cgibin/piece-info.cgi?id=263)
"The Entertainer" by Scott Joplin and is licensed under the
[Public Domain](https://www.mutopiaproject.org/legal.html#publicdomain).
