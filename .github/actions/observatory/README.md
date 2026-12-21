# Stellar Contract Observatory Action

Composite action that installs the CLI and runs `inspect`, `diff`, `compat`, or
`verify` against contract artifacts, writing a JSON report (and optionally a
SARIF report for `inspect`).

By default the action downloads the prebuilt CLI release asset for the runner's
OS/architecture, verifies its published `.sha256` checksum, extracts it under
`RUNNER_TEMP`, and prepends it to `PATH`. No Rust toolchain is needed. It fails
closed on unsupported platforms, missing assets, or checksum mismatches.

## Inputs

| Input | Default | Meaning |
| ----- | ------- | ------- |
| `command` | `inspect` | `inspect`, `diff`, `compat`, or `verify`. |
| `wasm` | required | Artifact to inspect, or updated artifact for `diff`/`compat`/`verify`. |
| `baseline` | empty | Baseline artifact; required for `diff` and `compat`. |
| `report` | `observatory-report.json` | Path for the JSON report. Not written and left empty when `format` is `sarif`. |
| `format` | `json` | Output format: `json`, or `sarif` for `inspect` with `security: true`. |
| `sarif` | `observatory-report.sarif` | Path for the SARIF 2.1.0 report when `format` is `sarif`. |
| `security` | `false` | Run bounded interface/artifact heuristics during inspect. Required for `format: sarif`. |
| `policy-file` | empty | Compatibility policy document inside the workspace; `compat` only. |
| `failure-threshold` | empty | `strict`, `lenient`, or `additive` compatibility failure threshold; `compat` only. |
| `version` | `v0.1.0` | Release tag to download when `path` is empty and `install` is `release`. |
| `install` | `release` | `release` downloads the pinned, checksum-verified binary; `git` runs `cargo install --git` from `repository`/`ref`. |
| `repository` | `Tech-Cred/stellar-contract-platform` | Repository to download the release from, or install from with `install: git`. |
| `ref` | `main` | Git ref, tag, or commit to install from when `install` is `git`. |
| `path` | empty | Local `observatory-cli` crate path; takes precedence over `install` and `version`. |
| `contract` | empty | Deployed contract id (`C...` StrKey); required for `verify`. |
| `rpc-fixture` | empty | Offline JSON RPC fixture; required for `verify`. Live RPC is not supported yet. |
| `network` | empty | Network label for `verify` (for example `testnet`); forwarded as `--network` when set. |

`policy-file` is forwarded to `compat --policy-file` and must name an existing
file that resolves inside the workspace. `failure-threshold` is forwarded to
`compat --policy`; `strict` fails on breaking changes (exit `6`), while
`lenient` reports them as notes and exits `0`. Leave both empty to keep the
project/config default policy. The two inputs cannot be combined; the policy
document already defines the rules.

`verify` forwards to `verify artifact <wasm> --contract <id> --rpc-fixture
<file> --json`. A missing `rpc-fixture` is rejected with exit `2` before the CLI
runs because live RPC verification is not wired into the action yet.

`format: sarif` is accepted only for `inspect` with `security: true`; it runs
`inspect <wasm> --security --format sarif`, validates the SARIF document, writes
it to `sarif`, leaves the JSON `report` output empty, and appends a SARIF
summary. Any other command/format combination exits `2` with an `::error::`
annotation before invoking the CLI.

## Outputs

- `exit-code`: the CLI exit code.
- `report`: the JSON report path; empty when `format` is `sarif`.
- `sarif`: the SARIF report path; empty unless `inspect` ran with `format: sarif`.

## Example

```yaml
- uses: actions/checkout@v5
- name: Inspect (SARIF for code scanning)
  uses: Tech-Cred/stellar-contract-platform/.github/actions/observatory@main
  with:
    command: inspect
    wasm: contract.wasm
    security: "true"
    format: sarif
    sarif: observatory.sarif
- uses: github/codeql-action/upload-sarif@v3
  with:
    sarif_file: observatory.sarif
- name: Compatibility gate with a repository policy
  uses: Tech-Cred/stellar-contract-platform/.github/actions/observatory@main
  with:
    command: compat
    baseline: baseline.wasm
    wasm: contract.wasm
    policy-file: .github/observatory-policy.yml
    report: observatory-compat.json
- name: Verify the artifact against an offline RPC fixture
  uses: Tech-Cred/stellar-contract-platform/.github/actions/observatory@main
  with:
    command: verify
    wasm: contract.wasm
    contract: CAEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQTD2L
    rpc-fixture: ci/rpc-fixture.json
    network: testnet
    report: observatory-verify.json
```

Use `continue-on-error: true` on a step when its report should be advisory, or
inspect `steps.<id>.outputs.exit-code` to gate explicitly. To build from source
instead of the downloaded release, set `install: git` (with `ref`) or `path` to a
local checkout; add `dtolnay/rust-toolchain` when using either cargo mode.
