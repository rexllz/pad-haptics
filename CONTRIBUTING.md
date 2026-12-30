# Contributing

Reports from controllers that are not listed yet are the most useful thing you can give it.

## Telling what a controller shows

Connect it, run `pad-haptics probe`, and put what it prints in an issue, with the name of the
controller and how it is connected: cable, receiver or Bluetooth, and the mode its switch is
in. `probe` reads sysfs only, opens nothing and prints no serial number.

If something was tried, say what was felt and where. `pad-haptics ui` is made for that.

## Adding a controller

The [safety rules](docs/design.md#rules-that-keep-a-controller-safe) hold for every change. For a new vendor channel that means:

- **Every command has a source** that others can read: the maker's own documentation, an
  open-source driver, or a capture of the maker's software talking to the controller. Name
  it in the protocol document, next to the fact it gives.
- **Only commands that act now** and are forgotten when the controller restarts. Nothing that
  updates firmware, enters a factory or test mode, pairs, calibrates or stores a setting, and
  no trying of command numbers to see what they do.
- **No code or files of a controller maker**, and no code copied from a project whose licence
  does not allow it. Describe a protocol in your own words.
- **A typed function for each command**, in a crate of its own that does no I/O, as the
  crates under `crates/*-proto` are. No function that sends bytes handed to it.
- **Makers and models are named in one place.** A new protocol gets a crate, a module and a
  document of its own, one entry in the table in `crates/pad-haptics/src/protocols.rs`, and
  a row in `docs/controllers.md`. The README, the commands and the general code name no
  maker: they speak of kinds of actuators and of ways to reach them.
- **The channel is checked before it is written to**: it has to declare the reports it would
  be given.
- **Motors stop on every way out**, and a test fails when a rule is taken out.
- Say in the pull request which controllers you tried it on.

## Checks

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

Tests that need a controller are ignored by default, and some of them make it vibrate for a
moment. Where more than one controller is connected, `PAD_HAPTICS_PAD=name` chooses the one
that the tests going through the kernel use.
