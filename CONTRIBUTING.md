# Contributing to Cinder

Thanks for helping improve Cinder.

## Local Setup

Requirements:
- Rust (edition 2021, stable toolchain)
- `libopus-dev` and `pkg-config`
- `ffmpeg` (optional, for fallback decoding and `cinder doctor`)

```bash
git clone https://github.com/titanxdevz/cinder.git
cd cinder
cargo test --locked
cargo build --release
./target/release/cinder doctor
```

## Pull Request Rules

PRs are checked automatically by `.github/workflows/pr-format-guard.yml`. **PRs that do not match the required format are automatically closed** until updated.

1. **Title** must follow [Conventional Commits](https://www.conventionalcommits.org/):
   - `feat: ...`
   - `fix: ...`
   - `perf: ...`
   - `refactor: ...`
   - `docs: ...`
   - `test: ...`
   - `chore: ...`
   - `ci: ...`
   - Optional scope allowed, e.g. `fix(voice): handle close code 4017 reconnect`.
2. **Body** must use `.github/PULL_REQUEST_TEMPLATE.md` and keep all required headings:
   - `## Summary`
   - `## Type of change`
   - `## Testing`
   - `## Checklist`
3. **Verification**: include what you actually ran (e.g. `cargo test --locked`, `cinder doctor`, or smoke test output). Do not claim tests passed if you did not run them.

## Code Guidelines

- Keep changes focused and minimal; one PR per bug or feature.
- Never commit secrets, tokens, `cinder.toml`, or `.temp-pass`.
- Add unit tests for protocol parsing, source resolution, DSP, or voice state changes.
- Run `cargo fmt --check` and `cargo test --locked` before pushing.

## Reporting Issues

Use the structured issue forms under `.github/ISSUE_TEMPLATE/`:
- **Bug report** for crashes, REST/WS mismatches, or build failures.
- **Playback / voice issue** for Discord VC, DAVE E2EE, audio quality, or source bugs.
- **Feature request** for new sources, filters, config options, or API routes.
