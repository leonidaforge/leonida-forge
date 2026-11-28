# Animation

Native animation decoding, skeleton binding and time-dependent sampling. The
format side, meaning which bytes hold a clip, an animation and a track, is
documented in the research repository under `formats/animations/`.

## Layers

| Layer | Location | Responsibility |
| ----- | -------- | -------------- |
| Native decoder | `crates/rage9/src/clip` | Reads the clip dictionary, enumerates clips and animation dictionaries, decodes one `crAnimation` on demand: blocks, channel classes, track samples |
| Shared data | `crates/animation` | `Clip`, `ClipTrack`, `Binding`, `Sampler`; no native bytes, no graphics, no UI |
| Pose | `crates/scene/src/pose.rs` | Per-bone local deltas over an immutable skeleton |
| Skinning | `crates/scene/src/skin.rs` | `SkinningMatrices`, CPU deformation, influence policy |
| Renderer | `crates/renderer` | GPU skinning, joint matrix buffer, skeleton overlay |
| Consumer | `examples/animation-consumer` | An external caller with no game path |

`lforge-rage9` owns the proprietary structures; `lforge-animation` turns one
decoded animation into a reusable clip and evaluates poses from it. The renderer
never parses an animation resource, and `lforge-animation` does not depend on the
renderer, GPUI or a device.

## What the decoded data establishes

The sampled rows support these readings, each checked against a second source:

- A bone rotation channel stores the bone's **absolute local rotation**. The
  first sample of every resolved track equals the skeleton's stored local
  rotation to within 0.005 degrees (median) on a 596-bone skeleton.
- A bone translation channel stores the bone's **absolute local translation** in
  the parent's space; its first sample equals the stored local translation on
  every resolved track that carries a static value.
- Samples are **uniform** at `duration / (frame_count - 1)`. The rows name 30, 15
  and 10 Hz slices of one source, and each slice's `(frame_count - 1) / duration`
  equals the rate its clip binding applies.
- A track target is a **skeleton bone identifier**. The identifier equals the
  JOAAT of the stored bone name: all 596 bones of the sampled skeleton satisfy
  it, and the animation tracks name the same words.
- A bone with no track keeps its stored local transform. No default-value table
  exists in the animation record, so the reference pose is the only behaviour
  the data supports.

Interpolation between stored samples is **not** established. `SampleRule`
therefore keeps exact stored sample evaluation as the default and names the
smoothed rule separately.

## API

```rust
let dictionary = lforge_rage9::clip::read_dictionary(system)?;   // clips and animation refs
let animation = lforge_rage9::clip::read_animation(system, at, key)?; // one animation, on demand
let clip = lforge_animation::Clip::from_native(&animation)?;     // reusable samples
let sampler = lforge_animation::Sampler::new(&clip, &skeleton);
let binding = sampler.binding();                                 // resolved/unresolved/ambiguous
let sample = sampler.sample(&skeleton, 0.35, SamplePolicy::default())?;
let matrices = lforge_scene::SkinningMatrices::build(&skeleton, &sample.pose)?;
```

`Clip::from_native` copies the decoded channels; sampling never re-reads the
resource. `Sampler::sample` always starts from `Pose::reference` and applies the
clip's absolute local transforms as deltas:

```text
R_local = R_bind_local * R_delta   =>  R_delta = R_bind_local^-1 * R_animation
t_local = t_bind_local + t_delta   =>  t_delta = t_animation - t_bind_local
```

Because the conversion happens once, in the sampler, an evaluated pose satisfies
`R_local == R_animation` without the reference transform being applied twice.

`Binding` reports the namespace, one resolved bone per track, ambiguous targets
(one identifier on several bones, never assigned), unresolved targets (no bone
carries the identifier, never defaulted to bone zero), duplicate bone+channel
pairs, and how many bone names hash to their identifier.

## Sampling policy

| Choice | Values | Meaning |
| ------ | ------ | ------- |
| `SampleRule` | `Stored` (default), `Smooth` | Nearest stored sample; or slerp/lerp between adjacent samples with shortest-path sign handling |
| `TimeOutside` | `Reject` (default), `Clamp`, `Loop` | Caller policy for a time outside the clip; looping is not a native statement |

Sampling at time A, then B, then A returns the same pose for each A. A
non-finite time, a non-finite channel value or a degenerate quaternion is
rejected rather than repaired.

## Channels that are not applied

A channel key that is neither `0x98E1750C` (bone rotation) nor `0xF791A95F`
(bone translation) is preserved with its key and value type but not applied; the
sample reports it under `unsupported_channels`. The rows carry
`genericcontrol`, `genericcontrol`-valued floats, camera tracks and a
zero-target track with an unknown channel. No scale channel was observed, so no
scale is sampled; the skeleton representation stays identity-scale.

## `.zpm` motion clips

A `.zpm` dictionary stores `.motion` clips whose record keeps a key where a
`.zcd` clip keeps its path, and whose animation array holds keys without inline
animations. The decoder enumerates those clips with `ClipForm::Motion`, reports
they are not sampling eligible, and does not read the `.zcd` fields in their
place.

## Limits

| Limit | Value | Rationale |
| ----- | ----- | --------- |
| Clips per dictionary | 8,192 | Recovers the largest sampled container with margin |
| Animation dictionaries | 1,024 | The largest sampled dictionary holds 4 |
| Animations per dictionary | 8,192 | Bounded map walk |
| Map nodes visited | 65,536 | Cycle and fan-out guard |
| Tracks per animation | 4,096 | Largest sampled animation holds 143 |
| Blocks per animation | 1,024 | Largest sampled animation holds 3 |
| Decoded values per animation | 4,194,304 `f32` (16 MiB) | Checked before allocation |
| Decoded values per block | Same cap | Blocks are decoded before stitching |
| Frame count | `u16` | The record stores it as `u16` |
| Sample bit width | 32 | Quantized descriptors |

A block is decoded into four float slots per track, so `4 * tracks * frames`
floats are live at once; the cap is checked with checked arithmetic before the
allocation. Enumeration never decodes a block, and sampling a decoded clip does
not touch the resource again.

## Example

```text
lforge archive extract <archive> --enter row:<n> --row <row> --output clip.zcd
lforge archive extract <archive> --enter row:<n> --row <row> --output model.zft
animation-consumer --animation clip.zcd --model model.zft --member 0 \
    --list-clips --list-tracks --time 0,0.5,1.0 --render out --compare
```

`--system-length` supplies the model's system-segment length when the
system/graphics boundary is ambiguous from the bytes alone; the archive layer
knows the exact boundary.

## Current scope

- A full-geometry character body with the biped skeleton was not reachable: the
  biped body fragments in the corpus carry the 596-bone skeleton and a 25-vertex
  placeholder, not body geometry. Sampling and skinning are demonstrated on that
  resource, and its scope is reported as a proxy.
- Root motion is not given a separate meaning. A track on a root bone is an
  ordinary bone track; the zero-target channel is preserved as unsupported.
- `.zpm` motion clips are enumerated but not sampled; their animation keys name
  data this decoder does not locate.
- No animation container with external animation references was decoded.
