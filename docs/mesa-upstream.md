# What goes to Mesa, and how

Checked on 2026-12-25 against Mesa `main`, branch `staging/26.3` and [Mesa's rules](https://docs.mesa3d.org/submittingpatches.html).

## The rules that matter to us

- **Texts must be a person's own words:** issues, comments, merge requests, commit messages. A tool may be used for research, not to write them. So this page gives facts, not a text to paste.
- **No tool may submit anything by itself.** The person who sends it has read and understood it, and answers the questions.
- Code made with a language model needs a line in the commit: `Assisted-by: LLM`, or `Generated-by: LLM` if the model wrote nearly all of it. No product names, no `Co-authored-by`.

## What to send

| Subject | State upstream | To do |
|---|---|---|
| Register limit twice too high at double thread size: GPU hang | [MR 45517](https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/45517), merged on 2026-10-23, one commit, `29db4909d4e8`. It has no `Fixes:` or `Cc: mesa-stable`, so nobody took it into 26.3 | **Ask for it in 26.3,** with a comment on the MR. Facts below |
| Integer dot product reads its accumulator wrongly | [Issue 17155](https://gitlab.freedesktop.org/mesa/mesa/-/issues/17155), open, names the Adreno 650 | A comment that we see it too, if it helps. Facts below |
| Byte loads from storage buffers | **Not a Mesa bug.** On this GPU Turnip says `storageBuffer8BitAccess = false` | Nothing for Mesa. Report to [ggml](https://github.com/ggml-org/ggml): its shaders for reading rows of a quantized matrix use the feature without a check |

Our patch 0002 would be refused for a good reason: it makes a program work that ignores what the driver told it.

## Facts for MR 45517

- Adreno 650, Lenovo TB371FC, Linux 7.3.10, Mesa 26.3.2 from Fedora 45.
- ggml's Vulkan backend with a 2B speech model: the GPU hangs at the first run, one hangcheck, the desktop recovers.
- 26.3.2 with only this commit added: about 16 runs without a fault.
- The commit applies to 26.3.2 without changes ([our copy](../tools/asr/mesa/0001-ir3-register-limit.patch)).

## Facts for issue 17155

- Same machine and versions. The model's output is garbage.
- `GGML_VK_DISABLE_INTEGER_DOT_PRODUCT=1` gives the right output, at the same speed. So does the workaround patch from the issue.

## Steps for the person who sends it

1. Sign in at gitlab.freedesktop.org. A new account may need to be confirmed before it can comment.
2. Read the MR and the facts above. Write two or three sentences of your own. Any language model stays out of the wording.
