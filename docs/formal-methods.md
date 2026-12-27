# Formal methods in tree-police: a learning path

A self-study curriculum for Lean and for fuzzing in CI, where every exercise
lands on real code in this repo. The pieces are already wired up; each phase
explains one of them and gives you something to change.

## What's here

```text
src/suppress.rs        parse_directive: pure parser for `tree-police: ignore…` comments
formal/                Lean 4 project (core Lean only, no Mathlib)
  TreePolice/Severity.lean   warm-up model + proofs for src/severity.rs
  TreePolice/Suppress.lean   model of parse_directive and Suppressions::apply + proofs
  Oracle.lean                the model as a CLI: JSON string in, JSON parse out
tests/props.rs         proptest properties (run by plain `cargo test`)
tests/lean_oracle.rs   differential test: Rust vs the Lean model, same random inputs
fuzz/                  cargo-fuzz targets (libFuzzer, coverage-guided)
.github/workflows/verify.yml   proofs, differential test and fuzzing on every PR; longer fuzzing nightly
.github/workflows/ci.yml       `cargo test`, tests/props.rs included, on every PR
```

The three techniques answer different questions:

| Technique | Question it answers | Strength | Blind spot |
| --- | --- | --- | --- |
| Property tests (`tests/props.rs`) | Does the invariant hold on thousands of generated inputs? | Cheap, shrinks failures to a minimal input | Only as good as the generator |
| Fuzzing (`fuzz/`) | Can *any* input crash it or break an assertion? | Evolves inputs using coverage, finds odd paths | Needs an assertion to check; no notion of "correct" |
| Lean proofs (`formal/`) | Does the property hold for *every* input? | Exhaustive, machine-checked | Proves things about the *model*, not the Rust |
| Differential test (`tests/lean_oracle.rs`) | Does the Rust behave like the model? | Ties the proofs back to the shipped code | Sampling again: agreement on tested inputs only |

The last row is the important one. A proof about a model you never compare
with the real code only tells you about the model. AWS's Cedar policy
language works this way: a Lean specification with proofs, plus differential
random testing of the Rust implementation against it. tree-police does the
same thing on a much smaller scale.

## Commands

```bash
direnv allow             # dev shell now includes elan and cargo-fuzz
just test                # unit + CLI + query cases + property tests
just lean                # build formal/, which checks every proof
just lean-oracle 200000  # Rust vs Lean on 200k generated comments
just fuzz suppress_python 300
```

The first `just lean` downloads the Lean toolchain pinned in
`formal/lean-toolchain` (about 600 MB).

## Phase 0: orientation (an evening)

- Watch the talk at the top of your notes and read the Anthropic piece on
  formal verification. The point to take away: an LLM may write a proof, but
  the Lean kernel checks it. If `lake build` passes and there is no `sorry`,
  you can trust the proof without trusting whoever (or whatever) wrote it.
  That's why the combination is interesting.
- Skim `src/suppress.rs` and `formal/TreePolice/Suppress.lean` side by side.
  Match each Rust line to its Lean line.

## Phase 1: Lean basics (1 to 2 weeks)

**Resources:** [Natural Number Game](https://adam.math.hhu.de/) (Tutorial,
Addition and Multiplication worlds), then chapters 1 to 5 of
[Theorem Proving in Lean 4](https://leanprover.github.io/theorem_proving_in_lean4/)
(dependent types, propositions, quantifiers, tactics).

**What to learn:** `theorem`, `by`, `rfl`, `simp`, `cases`, `induction`,
`intro`, `exact`, and how to read the goal view in VS Code with the Lean 4
extension.

**Exercises in this repo:**

1. In `Severity.lean`, prove `ofStr? "bogus" = none`, then a general version:
   `ofStr? s = some x → s ∈ ["log", "info", ...]`. Hint: `unfold ofStr?` and
   `split`.
2. `Severity` has no `LE` instance. Define `a ≤ b := a.rank ≤ b.rank` and
   prove transitivity and totality. That's the order `--min-severity` relies
   on.
3. In `Suppress.lean`, prove `splitComma_ne_nil : splitComma s ≠ []` by
   induction on `s`. The comment calls the `[] => [[]]` branch "unreachable";
   this proof shows it is.

## Phase 2: Lean as a programming language (1 week)

**Resources:** [Functional Programming in Lean](https://lean-lang.org/functional_programming_in_lean/),
chapters 1 to 4 (structures, type classes, monads, `IO`).

**What to learn:** how `Oracle.lean` reads stdin, parses JSON, and calls the
model. Why the model works on `List Char` rather than `String`: proofs about
lists are plain structural induction, while the `String` API is built for
fast execution and is harder to reason about.

**Exercises:**

1. Model `Selector::parse` (`src/config.rs`) in Lean. Add a second oracle
   mode, e.g. a `{"selector": "..."}` input line, and a second differential
   test.
2. Prove the round-trip property for your model:
   `parse (display s) = some s` whenever `parse` accepted the input. The
   Rust version is in `tests/props.rs` and `fuzz/fuzz_targets/selector_roundtrip.rs`.
   You now have the same claim checked three ways.

## Phase 3: differential testing (a weekend)

**What to learn:** a model that's wrong in a way you didn't anticipate is the
usual failure, and differential testing is how you catch it.

**Exercises:**

1. In `Suppress.lean`, change `trimStart` to use `Char.isWhitespace` instead
   of `isWs`, then run `just lean-oracle`. proptest finds the mismatch and
   shrinks it to `"tree-police:\u{a0}0"`: Lean's `Char.isWhitespace` is
   ASCII-only, Rust's `char::is_whitespace` is Unicode. Revert the change.
2. Make the Rust side wrong instead, e.g. `split_word` without `-`. The same
   test fails from the other direction.
3. Remove the Unicode-whitespace arm from the generator in
   `tests/lean_oracle.rs` and redo exercise 1. How many cases does it take to
   find the bug now? This is the "only as good as the generator" blind spot
   in practice.

## Phase 4: fuzzing in CI (a weekend)

**Resources:** the [Rust Fuzz Book](https://rust-fuzz.github.io/book/)
(cargo-fuzz chapters), and libFuzzer's
[options](https://llvm.org/docs/LibFuzzer.html#options) (`-max_total_time`,
`-dict`, `-only_ascii`).

**What to learn:** a fuzz target is a property test where the fuzzer, not
you, decides what to try next, steered by code coverage. The corpus is the
fuzzer's memory between runs. `verify.yml` caches it so every CI run starts
from where the previous one stopped.

**Exercises:**

1. `just fuzz suppress_python 120`, then `cargo fuzz coverage suppress_python`
   to see which lines it reached.
2. Write a `fuzz/dict/directive.dict` containing `"tree-police:"`,
   `"ignore-next-line"`, `"["`, `"category:"`. Pass it with `-dict=` and see
   how much faster new coverage appears.
3. Write a target for config-file parsing (`src/config.rs`). Decide what it
   should assert, beyond "doesn't panic".
4. Read the `fuzz` job in `verify.yml`: 60 s per target on PRs, 15 min
   nightly, crash inputs uploaded as artifacts. Change the nightly budget and
   trigger it with `workflow_dispatch`.

## Phase 5: write the spec first (ongoing)

So far the model follows the code. Now let it lead.

Building the model turned up this behaviour:

```python
print(x)  # tree-police: ignore [forbidden_print]   <- note the space
```

Because of the space, `[forbidden_print]` was not read as a selector list.
The comment became a bare `ignore` and suppressed **every** rule on that
line. `src/suppress.rs` already promised that "an unknown selector never
widens to 'every rule'", and this was the same kind of silent widening.

It was fixed spec-first, the way this phase is meant to work:

1. Decide the intended behaviour: accept the space.
2. Write it as a Lean theorem **before** changing any code:
   `trimStart_ws_bracket` / `parseSelectors_ws_bracket` in `Suppress.lean`
   say whitespace before `[` never changes how the list is parsed.
3. Change the Lean model until the theorem holds (`parseDirective` now
   trims before `parseSelectors`), then change the Rust the same way
   (`rest.trim_start()` in `parse_directive`). `just lean-oracle` confirms the
   two agree again; `space_before_selector_list_keeps_the_list` in
   `tests/props.rs` and the `example` in `Suppress.lean` pin the result.

**Exercise:** do the same for a behaviour of your choice, e.g. make
`tree-police: ignore[]` (an empty list, which today suppresses nothing,
silently) a warning. Theorem first, then the model, then the Rust.

This is spec-first development in miniature, and a good task to hand to an
LLM: the theorem defines "done", the kernel checks the proof, and the
differential test checks the Rust. Watch for spec gaming, though (see the
next section): the cheapest way to prove "never `selectors := none`" is a
parser that rejects every directive.

## Lessons from Anthropic's formal-verification work

[Anthropic's write-up](https://www.anthropic.com/research/formal-verification)
describes Claude turning existing OSS-Fuzz harnesses into specs ("this entry
point never crashes on any input below a size limit") and proving them on the
compiled binaries, across more than a hundred libraries. Several of its
lessons map directly onto this repo.

1. **A fuzz target is a spec nobody has proved yet.** They went from tests
   to specs to proofs, not from a textbook to proofs. `fuzz/fuzz_targets/parse_directive.rs`
   already states a spec: no panic, and no blank selectors. Fuzzing samples
   inputs; a proof covers all of them, including inputs too large or too
   unlikely for a fuzzer to try.

   *Exercise:* turn that target into a [Kani](https://model-checking.github.io/kani/)
   proof, which checks the Rust itself for every input up to a bound:

   ```rust
   #[cfg(kani)]
   #[kani::proof]
   #[kani::unwind(10)]
   fn parse_directive_never_panics() {
       let bytes: [u8; 8] = kani::any();
       if let Ok(text) = std::str::from_utf8(&bytes) {
           if let Some(Ok(d)) = parse_directive(text) {
               for item in d.selectors.unwrap_or_default() {
                   assert!(!item.trim().is_empty());
               }
           }
       }
   }
   ```

   Raise the array size and see how proof time grows. That is the cost the
   article pays in tokens and compute at much larger scale.

2. **Prove the real thing, or test the gap.** They proved properties of the
   binary itself so they didn't have to trust a hand-written model. This repo
   proves things about a Lean model and relies on `tests/lean_oracle.rs` to
   tie it to the Rust. The Phase 3 whitespace bug is exactly the
   model-vs-reality mismatch the article warns about. Kani (above) and Aeneas
   (below) close that gap from the other side.

3. **Spec gaming.** An agent asked to prove "never crashes" can make it true
   by changing the program to reject everything. The article's answer: log
   every patch an agent makes, review it, and reward proving *which* inputs
   it changes and how few. Here, `tests/cli.rs`, the query cases and the
   differential test are the patch audit: a gamed fix breaks behaviour they
   pin. When an LLM does Phase 5, read its diff to `src/` and `Suppress.lean`
   before reading the proof.

4. **Specs catch logic bugs, not just crashes.** One of their finds was an
   access restriction that silently wasn't enforced, with no crash to flag
   it. `ignore [x]` widening to every rule was the same kind of bug: no fuzzer
   reported it, because nothing panics. Only a statement of intent did.

5. **Write down what you trust.** A proof is only as good as its trusted
   base. They list the proof checker, the CPU and OS semantics, the compiler
   and the hardware. For this repo:

   | Trusted | What goes wrong if it's wrong |
   | --- | --- |
   | Lean kernel | A false theorem is accepted (very unlikely) |
   | The model in `Suppress.lean` | Proofs hold for code that isn't what ships |
   | `Oracle.lean` and the JSON shape in `tests/lean_oracle.rs` | The differential test compares the wrong things and passes |
   | The proptest generators | Real mismatches are never generated |
   | `native_decide`, if you use it | Trusts the compiler, not just the kernel (the repo uses `rfl`) |

   *Exercise:* add `#print axioms TreePolice.Suppress.apply_idem` to a scratch
   file. Anything besides `propext`, `Classical.choice` and `Quot.sound`
   (for example `sorryAx` or `Lean.ofReduceBool`) widens the trusted base.

6. **"Verified" isn't "bug-free".** The article says so plainly: proofs
   cover the entry points and assumptions they name, nothing else. Keep the
   fuzzing and property tests running alongside the proofs.

## Phase 6: going further

- [Mathematics in Lean](https://leanprover-community.github.io/mathematics_in_lean/)
  is the textbook for Mathlib. Use it once you need real algebra or order
  theory; this repo deliberately avoids Mathlib to keep builds fast.
- **Kani** (bounded model checking of Rust): it checks the Rust itself for
  all inputs up to a size bound. Try proving `split_word` never panics.
- **Aeneas** translates safe Rust into Lean, so you prove things about the
  real code rather than a hand-written model.
- **Verus** is Rust with proof annotations, checked by SMT.
- [Lean Zulip](https://leanprover-community.github.io/meet.html), `#new
  members` stream: the place to ask when a proof won't go through.
