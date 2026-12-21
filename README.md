# Dictate

Hold **Right Ctrl**, speak, let go. The text appears at your cursor, in any Windows program.

- **Fast.** The text usually lands within half a second of letting go.
- **Private.** Everything runs on your PC. Audio is never saved or sent anywhere.
- **Light.** One small exe written in Rust. It uses next to no CPU while it waits.
- **GPU or CPU.** It uses a dedicated graphics card if there is one, and the processor if not.

<img src="docs/preview.png" width="305" alt="The preview card: words arrive blurred and set into solid black">

While you speak, a small card follows the mouse pointer. Its bars move with your voice, and
words arrive blurred and set into solid black.

## Install

1. Download `Dictate-…-windows-x64.zip` from the [latest release](../../releases/latest).
2. Unpack it to where it should stay. Keep the files together.
3. Run `dictate.exe`. Its icon, a small black blob, appears in the tray (perhaps under the `^`
   arrow).

Needs 64-bit Windows 10 or 11 and about 0.5 GB of disk space.

- **"Windows protected your PC"** appears because the app is not signed. Choose *More info*,
  then *Run anyway*. If Smart App Control is on, Windows blocks unsigned apps altogether.
- **If Microsoft's Visual C++ runtime is missing**, Dictate says so and offers the download
  from Microsoft.
- **The first start** can take 15 seconds or so on a graphics card. Later ones take a second or two.

## Use

| Do this | Result |
| --- | --- |
| Hold **Right Ctrl**, speak, release | The text appears at the cursor |
| Double-tap **Right Ctrl** | Hands-free: listens until you tap it again |
| **Esc** while hands-free | Cancels |
| Right Ctrl + another key | Works as a normal shortcut, nothing is dictated |
| Right-click the tray icon | Start with Windows, Quit |
| Point at the tray icon | Shows which GPU or CPU does the work |

The blob in the tray is red while it listens. If the bars on the card stay flat, the
microphone hears nothing.

## Options

Add these to a shortcut's target:

| Option | Meaning |
| --- | --- |
| `--lang fr` | Language. The default is `en`. Supported: ar de el en es fr it ja ko nl pl pt vi zh, or `auto` to detect it (less reliable under 4 seconds). |
| `--cpu` | Never use the graphics card. |
| `--gpu` | Use an integrated graphics chip too. By default those are skipped: old drivers for them crash, and the CPU is quick enough. |
| `--unload-after 60` | Free the memory after 60 idle seconds. The default is 300. |

## Speed

Measured on a laptop with a Ryzen 9 4900HS (8 cores) and an RTX 2060 Max-Q:

| | Graphics card | CPU only |
| --- | --- | --- |
| Transcribing 10 seconds of speech | 0.12 s | 0.5 s |
| Memory while in use | 0.1 GB, plus graphics memory | 0.4 GB |
| Processor load while you talk | about 2% | about 20% |

Without a graphics card, the preview updates about once a second instead of three times.

## Good to know

- The final text is transcribed from the whole recording, so it can differ slightly from the
  preview.
- Text of 40 characters or more is pasted, and your clipboard is put back about half a second
  later. If the clipboard holds an image, spreadsheet cells or a password-manager entry, the
  text is typed instead and the clipboard is left alone.
- Windows blocks it in programs running as administrator, unless Dictate is too.

## Build

With [Rust](https://rustup.rs) installed, run `cargo build --release`. Put
`target\release\dictate.exe` next to `model.gguf` and the `engine` folder from a release.

[The release workflow](.github/workflows/release.yml) builds every download from this source,
fetches the engine and the model from their publishers, checks their SHA-256, and tests the
result on a machine without a graphics card.

## Credits

- Model: [Cohere Transcribe 2 Nano](https://huggingface.co/CohereLabs/cohere-transcribe-2.0-nano)
  (Apache-2.0), in the smaller
  [Q4_K_M version](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf) by
  handy-computer.
- Engine: [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (MIT).
- Dictate itself is under the [MIT licence](LICENSE). It is not affiliated with Cohere. See
  [THIRD-PARTY.md](THIRD-PARTY.md) for the rest.
