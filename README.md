# Kraken for Mac

**Developer alpha · v0.1.0-alpha.2 · Use at your own risk.** Use one test account, disposable data and a private network. Kraken can run commands and change files. Keep production systems and credentials out of this test.

[Owner and setup](https://github.com/Obscuretone/kraken-server/tree/v0.1.0-alpha.2) · [Mac app](https://github.com/Obscuretone/kraken-mac/tree/v0.1.0-alpha.2) · [Gateway and web](https://github.com/Obscuretone/kraken-relay/tree/v0.1.0-alpha.2) · [iPhone app](https://github.com/Obscuretone/kraken-iphone/tree/v0.1.0-alpha.2)

This is the native Apple Silicon desktop client. It can run providers locally or open a workspace on a paired owner. The `engine` submodule points to the matching `kraken-server` commit. Keep it there for the tagged release.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/chat-dark.png">
  <img src="docs/screenshots/chat-light.png" alt="Kraken for Mac showing a sample Codex chat, the TypeScript fix for archived notes and the command to test it.">
</picture>

<details>
<summary>See the sample search fix in Git Changes</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/git-dark.png">
  <img src="docs/screenshots/git-light.png" alt="Kraken’s split Git view comparing the original search function with the change that filters out archived notes.">
</picture>

</details>

## Build and pair

Use macOS 15+, Xcode command line tools, a current Rust toolchain, Python 3.11+ and OpenSSL. Follow the [four-repository build](https://github.com/Obscuretone/kraken-server/tree/v0.1.0-alpha.2) or unpack the combined source asset. From the folder containing the four projects, run these commands.

~~~sh
python3 kraken-server/release.py check
python3 kraken-server/release.py build "$HOME/kraken-alpha-kit" --mac
cd "$HOME/kraken-alpha-kit"
./kraken-link check
~~~

This produces `Kraken Alpha.app`, signed locally for development. It does not install or launch the app. Keep it in the kit. Use a dedicated macOS account. The app has a separate name and bundle ID but tools and provider profiles can still be shared within one OS account.

For a normal desktop window, install the Codex CLI locally and open the app. Choose **New Chat → Runs on → Link Installation…**. Paste a single-use invitation from the owner and choose **Review**. Compare the endpoint, workspace and installation ID. Enter the full owner certificate fingerprint from a separate trusted channel and choose **Link**.

For a remote-only viewer, use [the terminal pairing steps](https://github.com/Obscuretone/kraken-server/blob/v0.1.0-alpha.2/linking/guides/START-HERE.md#5-pair-a-gateway-or-a-terminal-client) on the Mac, then `./kraken-link view "$L"`. The owner handles provider access. Leave configuration sharing off. Record the approved device ID from the owner’s `devices` list so you can [disown the Mac](https://github.com/Obscuretone/kraken-server/blob/v0.1.0-alpha.2/linking/guides/RECOVERY.md) without having it in hand.

## Development

In a recursive clone of this repository run `cargo check --locked --all-targets`. If `engine/Cargo.toml` is missing, run `git submodule update --init --recursive` from the repository root first. Do not run a development build against your daily provider profile.

## Rights and reporting

Read [NOTICE.md](NOTICE.md) and [SECURITY.md](SECURITY.md) before use. Do not post chat content, credentials, private folders, pairing codes or screen recordings of sign-in in public issues.
