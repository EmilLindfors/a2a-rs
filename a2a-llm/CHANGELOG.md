# Changelog

All notable changes to this project will be documented in this file.
## [0.8.2](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.8.1...a2a-llm-v0.8.2) - 2026-12-25

### Documentation

- *(a2a-rs)* Describe the crate as it is, and compile what is shown

## [0.8.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.8.0...a2a-llm-v0.8.1) - 2026-12-02

### Other

- *(deps)* Base64 0.23, bon 3, webpki-roots 1.0, criterion 0.8

## [0.8.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.7.2...a2a-llm-v0.8.0) - 2026-10-20

### Added

- *(a2a-llm)* A thinking model, OpenRouter provider routing, and a pinned default

## [0.7.2](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.7.1...a2a-llm-v0.7.2) - 2026-10-18

### Fixed

- A model can leave an optional tool argument out on the OpenAI path

## [0.7.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.7.0...a2a-llm-v0.7.1) - 2026-10-15

### Added

- *(a2a-llm)* Derive the schema of the decision that answers a set of questions
- *(a2a-llm)* Ask a decision model typed questions and get probabilities back

## [0.7.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.6.0...a2a-llm-v0.7.0) - 2026-09-07

### Added

- *(a2a-llm)* A message carries bytes, not a description of them
- *(a2a-llm)* A tool schema reaches Gemini in the subset it takes

## [0.6.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.5.1...a2a-llm-v0.6.0) - 2026-09-04

### Added

- MCP for a data server — typed tools, resources, elicitation, names

## [0.5.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.5.0...a2a-llm-v0.5.1) - 2026-09-03

### Added

- A provider says whether the model refused its reasoning parameter

## [0.5.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.4.0...a2a-llm-v0.5.0) - 2026-09-03

### Fixed

- A machine with no CA bundle is an error, not a panic
- *(a2a-llm)* One Finish per stream, and a cut Gemini candidate keeps its reason

## [0.4.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.3.0...a2a-llm-v0.4.0) - 2026-09-01

### Added

- *(a2a-llm)* The response says why the model stopped

## [0.3.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.2.1...a2a-llm-v0.3.0) - 2026-08-31

### Added

- *(a2a-llm)* A context refusal carries the provider's window and token count ([#63](https://github.com/EmilLindfors/a2a-rs/pull/63))

## [0.2.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.2.0...a2a-llm-v0.2.1) - 2026-08-27

### Fixed

- Recognize llama.cpp's context-overflow error as one

## [0.2.0](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.1.1...a2a-llm-v0.2.0) - 2026-08-25

### Added

- *(a2a-llm)* Require a Gemini model rather than defaulting to an unlisted one
- Send `reasoning` to OpenAI and Gemini, and recover when a model refuses it

## [0.1.1](https://github.com/EmilLindfors/a2a-rs/compare/a2a-llm-v0.1.0...a2a-llm-v0.1.1) - 2026-08-18

### Documentation

- *(a2a-llm)* Give the crate a README
- The README described a workspace that no longer exists
- Repoint the last a2a-agents references at korps
