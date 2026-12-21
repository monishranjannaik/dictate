# Third-party parts

A release contains these besides Dictate itself.

| Part | What it is | Licence |
| --- | --- | --- |
| `model.gguf` | [Cohere Transcribe 2 Nano](https://huggingface.co/CohereLabs/cohere-transcribe-2.0-nano) by Cohere Labs. Changed: [handy-computer](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf) converted it to GGUF and quantised it to Q4_K_M. | Apache-2.0, in `licenses/Apache-2.0.txt` |
| `engine/` | [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) 0.6.0, unchanged, with ggml, miniz and Silero VAD | MIT, in `engine/licenses` |
| in `dictate.exe` | The [`windows`](https://github.com/microsoft/windows-rs) crates by Microsoft | MIT, in `licenses/windows-rs-MIT.txt` |
| in `dictate.exe` | The [Rust](https://github.com/rust-lang/rust) standard library | MIT or Apache-2.0 |

The Microsoft Visual C++ runtime is not included. Dictate links to Microsoft's download if a
PC lacks it.
