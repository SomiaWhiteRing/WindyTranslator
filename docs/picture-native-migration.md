# Native picture text migration

## Source and scope

The pre-native implementation immediately before the Rust backend switch is
the f788f226 source snapshot. It removes old-layout reuse and retains the
picture recognition/field assembly work recorded by 2b48292. The initial
native backend f064973 (also in the public ff19efe release) did not implement
most of that pipeline. This migration replaces its single dominant-colour
stripe recognizer; it does not restart the retired Python/PictureScan backend
or load an older picture layout.

The original picture recognition used Python/NumPy with the bundled Misaki
editions and Pillow's actual MS Gothic/PGothic/Mincho bitmap cells. The old
native PictureScan library was used by the last Python implementation for
System colour slot sampling, not as its entire recognition implementation.
The new Rust modules retain exact font masks, bearings, advances, ambiguous
readings, independent source colours, and exact native palette identities.

## New scheme and safety contract

* `source` decodes the original immutable bitmap (PNG, XYZ and documented
  uncompressed BMP forms), distinguishes source indices even for equal RGBAs,
  and grants a two-times reduction only when every physical sample agrees.
  Unsupported encodings/bit depths are diagnostics, not fake index images.
* `roles` binds actual resource identities, engine-resolved aliases, actual
  frame indices and program-controlled bitmap/numeric cells. Unknown
  metadata does not masquerade as a proven static resource.
* `glyph`/`locator`/ `joining` provide actual measured template evidence,
  preserve alternate identical shapes, and group physical text cells instead
  of substituting linguistic guesses. Large true-colour images can contain
  independently exact local planes; those are not source palette indices.
* `paper` verifies source primary ink, cast, outline, visible background
  and independent colour/period/phase observations. Shared-source inference
  is based on original exposed pixels, independent source fingerprints and
  matching geometric bands; overlapping contradictions remain pending.
* `fields` represents complete groups, including unknown and protected
  portions. A recognizable word fragment does not automatically become a
  translatable field. No input name, game-specific word list or old region
  identity is evidence of a valid new field.
* `render` rechecks source and target pixel geometry before constructing a
  plan. Source layers, hidden paper, actual glyph locations and colour
  segments, artwork slots, and available layout space are separately bound.
  Inline artwork is represented by an explicit required placeholder. Extra
  paragraphs, placement and strip resize are allowed only within independent
  source paper/edge evidence. The encoded result is decoded and checked
  before a caller commits it; errors leave other fields and original bytes
  alone. The native Windows painter also re-derives the current actual engine
  frame and program role before drawing.
* `pipeline` supplies fresh schema-2 layout and picture blocks on a genuine
  engine export. A prior layout is not replayed, nor is an inventory filename
  evidence that a source was scanned by the new scheme. Original backups and
  externally modified files are checked; old documents/translations are not
  silently erased. Manual readings use source glyph/physical evidence and
  explicit user origin labels; these do not count as automatic recognition.

This migration does not turn arbitrary unstructured art into a reconstructible
background. Unsupported/ambiguous/pending states remain distinct from
successfully exported complete fields. Colour equality is not a reason to overwrite a different native index or an
engine-transparent colour slot. Fully transparent *stored* paper is a
distinct model: all exposed pixels must establish one exact native index and
RGBA, with additional independent continuous paper observations. Partial
transparency, conflicting native aliases, and an unobserved image behind the
source are never inferred. A nonzero PNG tRNS key is not a claim about the
game's effective display alpha. Ordinary same-colour nonzero indices can
still be distinguished by some game extensions, so an unknowable hidden
index is not silently filled by visually equivalent palette voting.

Actual source cast extent is measured independently along each physical
axis, rather than blindly extending width and height together. On reuse of
a stored exchange proof, the original effect geometry is checked against
the actual frame, including in-frame predicted points just outside the
recorded rectangle. Finding such an unaccounted possible effect rejects the
write rather than claiming a neighbouring source graphic.
Data outside the supported picture asset categories is not silently added to
the picture translation scan.

## Reproduction and release gate

The separate pull-request-only Windows picture acceptance workflow runs the
locked backend test suite, an actual Windows glyph-provider comparison, and
the actual bundled RPGRewriter frame-index tests (including CP932 extension
codes). It then builds the actual desktop executable and packages just the
non-audio components needed for an isolated synthetic picture acceptance
test. This fixture ZIP is not asserted to be byte-identical to a full
distribution ZIP; the ordinary distribution-build workflow is unchanged.

The smoke test creates its own static pictures and tiny LCF fixtures. It does
not include private game screenshots, game media or user translations. It
asserts real formal blocks/owners, actual import/restore, unmodified source
outside verified writes, and the exact built executable identity.

The Windows font comparison requires the actual supported Microsoft fonts in
the Windows environment and a real Pillow provider. A missing font, alternate
font fallback, or a mismatch is not a passed test. The portable Misaki
comparison has a separate golden inventory and source-mask regression suite.

Local commands (from repository root):
 
```sh
cargo test --manifest-path native/desktop/Cargo.toml -p windy-backend --lib --locked
python scripts/test_picture_migration_package.py --self-test
```

The second command tests generation and container-validation logic only, not
the Windows executable. To run that acceptance against an actual Windows
build, supply its exact isolated fixture or full distribution ZIP and
commit:

```powershell
python scripts/test_picture_migration_package.py WindyTranslator-windows-nightly.zip --expect-commit <built-commit> --output picture-receipt.json
```

The historical acceptance matrix in `picture-translation-acceptance.md` and
`picture-recognition-plan.md` remains the behavioral reference, including
whole-field/character recall and precision, per-game coverage, protected
pixels, actual writing and restore and the normal full-project performance
limit. Its previous development and repeated holdout data are not a new
independent blind sample. A synthetic package smoke test, a Linux Misaki-only
scan of genuine images, or a green build alone does not establish the
historical Windows corpus equivalence requirement. No rollout or acceptance
claim should precede the corresponding exact-source results.

### Isolated scan-only comparisons

The PR-only Windows gate also compiles (but does not execute with private
inputs) the ignored test `recognition::actual_isolated_picture_scan`. It
calls the same natural scanning path with an explicit immutable source root,
existing actual frame index, modules directory, source encoding, worker
budget and fresh isolated output. It does not export scripts, create
translation owners, normalize an INI or write game pictures. Optional
`WINDY_SCAN_TRACE_NAMES` names a bounded JSON array of exact catalog resource
names outside the inputs. Only the selected assets' actual candidate cell
geometry, original proof status and groups are recorded to the fresh test
output. This diagnosis is excluded from the production executable at
compile time. Private inputs and traces must not be added to the repository
or uploaded to public CI.
