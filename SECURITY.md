# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately, not in a public issue, discussion or
pull request.

Use GitHub's private reporting form:
<https://github.com/EmilLindfors/a2a-rs/security/advisories/new>

A useful report says:

- which crate and version, and which features are enabled
- what an attacker can do, and what access they need first
- how to reproduce it, ideally with a small test or a few requests

If you have a fix, attach it to the private report rather than opening a pull
request.

## What happens next

The report is reproduced and assessed, and you are told the result. A confirmed
vulnerability is fixed in private, released, and then published as a GitHub
security advisory that credits you, unless you would rather not be named.

There is no guaranteed response time. Please keep the report private until a
fixed version is released.

## Supported versions

Fixes go into the latest release of each crate. Older releases do not get
backports; upgrade to the latest version to receive a fix.

## Scope

This policy covers the crates in this repository: `a2a-rs`, `a2a-web-client`,
`a2a-ap2`, `a2a-llm`, `a2a-mcp` and `a2acli`. For a problem in the A2A protocol
itself, report it to the [A2A project](https://github.com/a2aproject/A2A).
