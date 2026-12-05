# Contributing to River Pilot

River Pilot is open source under the [Apache License, Version 2.0](LICENSE) — you are
free to read the code, build it from source, and fork it.

## Pull requests

Because River Pilot moves quickly and most development happens internally, **we do not
accept unsolicited pull requests** and may close them without review.

If you want to propose a change or offer a small, targeted fix, open a
[GitHub Issue](https://github.com/riverai-org/river-pilot/issues) first to discuss it.
Once we agree on the approach, we may invite a scoped pull request.

## Bugs, ideas, and questions

- **Bugs and feature requests:** open an issue in
  [GitHub Issues](https://github.com/riverai-org/river-pilot/issues).
- **Usage questions and ideas:** start a thread in
  [GitHub Discussions](https://github.com/riverai-org/river-pilot/discussions).
- **Security vulnerabilities:** report them privately as described in
  [SECURITY.md](SECURITY.md). Do not open a public issue.

## Building and conventions

If you are building a fork or preparing an invited pull request:

- [docs/building.md](docs/building.md) covers prerequisites, build commands, and
  test suites.
- [AGENTS.md](AGENTS.md) holds the project's engineering rules (responsiveness,
  errors, telemetry, testing).
- Keep secrets and credentials out of commits and test fixtures (CI runs gitleaks).
- New files are covered by [REUSE.toml](REUSE.toml) as Apache-2.0; any code or
  assets adapted from elsewhere need their own annotation in `REUSE.toml` and
  license text in `LICENSES/`.

## License

River Pilot is licensed under [Apache-2.0](LICENSE). Invited contributions are
submitted under Apache-2.0 (Section 5) with no separate CLA or sign-off
required.
