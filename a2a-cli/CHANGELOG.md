# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.0](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.11...a2acli-v0.9.0) - 2026-12-25

### Added

- *(a2a-rs)* Speak gRPC, as server and client

### Documentation

- *(a2acli)* Record the official Python client against our server

### Fixed

- *(a2a-rs)* A refusal says over every binding what the specification has it say
- *(a2a-rs)* A subscription ends when its task does, and says so when it is refused
- *(a2a-rs)* Our clients can call an agent on the official Python SDK

### Other

- Merge pull request #150 from EmilLindfors/claude/laughing-archimedes-f7e3qd

## [0.8.11](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.10...a2acli-v0.8.11) - 2026-12-25

### Other

- Update Cargo.lock dependencies

## [0.8.10](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.9...a2acli-v0.8.10) - 2026-12-19

### Other

- Update Cargo.lock dependencies

## [0.8.9](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.8...a2acli-v0.8.9) - 2026-12-19

### Other

- Update Cargo.lock dependencies

## [0.8.8](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.7...a2acli-v0.8.8) - 2026-12-02

### Other

- Update Cargo.lock dependencies

## [0.8.7](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.6...a2acli-v0.8.7) - 2026-10-18

### Other

- Update Cargo.lock dependencies

## [0.8.6](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.5...a2acli-v0.8.6) - 2026-10-15

### Other

- Update Cargo.lock dependencies

## [0.8.5](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.4...a2acli-v0.8.5) - 2026-10-14

### Other

- Update Cargo.lock dependencies

## [0.8.4](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.3...a2acli-v0.8.4) - 2026-09-23

### Other

- Update Cargo.lock dependencies

## [0.8.3](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.2...a2acli-v0.8.3) - 2026-09-07

### Other

- Update Cargo.lock dependencies

## [0.8.2](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.1...a2acli-v0.8.2) - 2026-09-05

### Other

- Update Cargo.lock dependencies

## [0.8.1](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.8.0...a2acli-v0.8.1) - 2026-09-03

### Documentation

- A release-plz release with only skipped commits writes a release entry

## [0.8.0](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.7.3...a2acli-v0.8.0) - 2026-09-03

### Fixed

- A machine with no CA bundle is an error, not a panic
- *(a2acli)* `send --context-id` continues a conversation

## [0.7.3](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.7.2...a2acli-v0.7.3) - 2026-09-02

### Other

- Updated the following local packages: a2a-rs (0.8.3 -> 0.8.4)

## [0.7.2](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.7.1...a2acli-v0.7.2) - 2026-09-01

### Other

- Updated the following local packages: a2a-rs (0.8.2 -> 0.8.3)
- Updated the following local packages: a2a-llm (0.2.1 -> 0.4.0)
- Updated the following local packages: a2a-mcp (0.7.0 -> 0.7.2)

## [0.7.1](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.7.0...a2acli-v0.7.1) - 2026-08-29

### Other

- Updated the following local packages: a2a-rs (0.8.0 -> 0.8.2)
- Updated the following local packages: a2a-llm (0.2.0 -> 0.2.1)

## [0.7.0](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.6.1...a2acli-v0.7.0) - 2026-08-25

### Documentation

- Record the batch in CHANGELOG, NOTES and TODO

### Fixed

- End a stream the agent already answered, and refuse SubscribeToTask on a settled task
- Accept SendMessage with no task id ([#51](https://github.com/EmilLindfors/a2a-rs/pull/51))

## [0.6.1](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.6.0...a2acli-v0.6.1) - 2026-08-18

### Changed

- Move a2acli into a2a-cli/, publish a2a-llm 0.1.0

## [0.6.0](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.5.0...a2acli-v0.6.0) - 2026-08-15

### Added

- *(a2a-rs)* Carry the authenticated caller to the message handler
- *(a2acli)* List, stdin input, honest exit codes, and a next step
- *(a2acli)* Wait on the event stream, and test the binary end to end

### Fixed

- *(a2a-rs)* Redact the token in Debug, and stop a valid URL panicking

## [0.5.0](https://github.com/EmilLindfors/a2a-rs/compare/a2acli-v0.4.0...a2acli-v0.5.0) - 2026-07-31

### Added

- *(a2a-agents)* Close out the pre-release CLI audit

### Fixed

- *(a2a-rs)* Honour `return_immediately` on `SendMessage`

### Build

- Raise the minimum supported Rust version to 1.96

## [0.4.0](https://github.com/EmilLindfors/a2a-rs/releases/tag/a2acli-v0.4.0) - 2026-06-29

### Added

- *(a2acli)* Add A2A command-line client + promote auto_connect into a2a-rs

### Documentation

- *(changelog)* Note a2acli, auto_connect, and the web-client delegation

### Added

- *(a2acli)* New command-line client driving the `a2a-rs` `Transport` port: `card`, `send`, `get`, `cancel`, `stream`. Endpoint from `A2A_URL` (`--url`/`-u` override); `--transport auto|connectrpc|jsonrpc`; `--json` for machine-readable output. Auto mode negotiates the transport from the agent card with a direct-client fallback. Doubles as a manual cross-SDK interop harness.
