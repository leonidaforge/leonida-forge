# Animation

Native animation decoding, skeleton binding and time-dependent sampling. The
format side, meaning which bytes hold a clip, an animation and a track, is
documented in the research repository under `formats/animations/`.

## Layers

| Layer | Location | Responsibility |
| ----- | -------- | -------------- |
| Native decoder | `crates/rage9/src/clip` | Reads the clip dictionary, enumerates clips and animation dictionaries, decodes one `crAnimation` on demand: blocks, channel classes, track samples |
| Shared data | `crates/animation` | `SourceAnimation`, `ClipSlice`, `SourceTrack`, `Binding`, `Sampler`; no native bytes, no graphics, no UI |
| Playback | `crates/animation/src/playback.rs`, `crates/animation/src/session.rs` | `PlaybackController` (monotonic clock) and `AnimationSession` (one binding, one skeleton, one playhead); no window, no renderer |
| Pose | `crates/scene/src/pose.rs` | Per-bone local deltas over an immutable skeleton |
| Skinning | `crates/scene/src/skin.rs` | `SkinningMatrices`, CPU deformation, influence policy |
| Renderer | `crates/renderer` | GPU skinning, joint matrix buffer, skeleton overlay |
| Consumer | `examples/animation-consumer` | An external caller with no game path |

`lforge-rage9` owns the proprietary structures; `lforge-animation` turns one
decoded animation into a reusable timeline and evaluates poses from a slice of
it. The renderer never parses an animation resource, and `lforge-animation` does
not depend on the renderer, GPUI or a device.

Playback is a clock, not a loop. `PlaybackController` derives the clip-local
position from an anchor on every call, so a late frame cannot change the rate and
a pause does not drift. Every method that observes time takes it as a parameter.
`AnimationSession` pairs one `SourceAnimation`, one `ClipSlice`, one `Binding` and
one skeleton with that clock, and `step_sample` moves the playhead onto a stored
sample index rather than an arbitrary time. The windows are described in
[animation-viewer.md](animation-viewer.md).

## Source animation, clip slice, and time

Three things a caller can mean by "an animation" are separate types:

| Type | Meaning |
| ---- | ------- |
| `SourceAnimation` | One decoded native animation record: a complete timeline shared by every clip that binds it |
| `ClipSlice` | The interval of that timeline one clip binding selects, plus the rate that maps clip time onto it |
| `Sampler` | A slice bound to a skeleton, evaluating clip-local time into a `Pose` |

A binding stores `start`, `end` and `rate`, and

```text
source_time   = start + clip_time * rate
clip_duration = (end - start) / rate
```

A clip can bind several animations, or several intervals of one animation.
`Sampler::new` takes the slice explicitly, so no caller samples the whole source
timeline by accident, and `Sample` reports `clip_time`, `source_time` and the
stored `source_sample` it evaluated.

On the sampled rows both slice ends sit exactly on a source sample index. For
`pack:/walk_right_rf_90.clip` in one dictionary the three bindings select source
samples 86..=141, 44..=72 and 30..=49 of three animations at rates 1.0, 1.018182
and 1.036364, and each yields the same 1.833333 s of clip time. Selecting among
the slices of one clip, and blending between them, is not implemented; the
example refuses to pick one when there are several.

## What the decoded data establishes

The sampled rows support these readings, each checked against a second source:

- A bone rotation channel stores the bone's **absolute local rotation**. Where
  an animation and a skeleton come from the same rig, the first sample of a
  track equals the skeleton's stored local rotation to within 0.005 degrees
  (median) on a 596-bone skeleton. Where they come from different rigs they do
  not, and the delta then carries the difference: the ambient body proxy stores
  a half turn about Z as its root local rotation `(0, 0, 1, 0)`, the vehicle
  door animation stores `(0.0336, 0, 0, 0.9994)` there, so the root delta is
  179.9983 degrees.
- A bone translation channel stores the bone's **absolute local translation** in
  the parent's space; its first sample equals the stored local translation on
  every resolved track that carries a static value.
- Samples are **uniform** at `duration / (frame_count - 1)`. A binding's `rate`
  is source seconds per clip second, not a resampling of the source: the 30, 15
  and 10 Hz slices named by the rows are different intervals of one source, and
  each slice's stored sample interval divided by its `rate` gives the clip's own
  sample interval.
- A multi-block animation repeats one frame: the first sample of each later block
  reproduces the block before it. On a two-block 1,023-frame animation the first
  sample of block 1 matches the last of block 0 to within 1.0e-3 in a quaternion
  component (up to sign) and 4.1e-4 in a translation, against 8.6e-2 and 3.0e-3
  for one real frame step. The decoder drops the repeat, so
  `sum(block frames) - (blocks - 1)` is the frame count; a mismatch is reported.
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
let source = lforge_animation::SourceAnimation::from_native(&animation)?; // reusable samples
let slice = lforge_animation::ClipSlice::from_binding(native_binding)?;   // interval and rate
let sampler = lforge_animation::Sampler::new(&source, slice, &skeleton)?;
let binding = sampler.binding();                                 // resolved/unresolved/ambiguous
let sample = sampler.sample(&skeleton, 0.35, SamplePolicy::default())?;   // clip-local seconds
let matrices = lforge_scene::SkinningMatrices::build(&skeleton, &sample.pose)?;

// Playback: one binding, one skeleton, one clock.
let mut session = lforge_animation::AnimationSession::new(std::sync::Arc::new(source), slice, skeleton.clone())?;
session.play(0.0);                     // monotonic seconds
session.advance(0.9);                  // position = anchor + elapsed * speed
let sample = session.sample()?;        // the pose at the current playhead
let summary = session.summary();       // resolved, unresolved, ambiguous, unknown
```

`SourceAnimation::from_native` copies the decoded channels; sampling never
re-reads the resource. `Sampler::sample` always starts from `Pose::reference`
and applies the clip's absolute local transforms as deltas:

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
sample reports it under `unsupported_channels`. On one sampled animation 48 of
143 tracks carry such a key: `0x2DEEFADD`, `0xF5C3A5B6`, `0x6DDEF121`,
`0x60D0644C`, `0x103CA38A`, `0x2BAC5820`, `0xA8219307`, `0xAF65CA97` and
`0xBD8D191D`. Their values are quaternions, vectors and scalars; several jump by
90 or 180 degrees between adjacent samples, so treating a quaternion-valued
channel as an orientation would be wrong. No scale channel was observed, so no
scale is sampled; the skeleton representation stays identity-scale.

A track whose target matches no bone is reported under `unresolved_targets` and
never applied. Counts are per track, not per key: one animation reports 3
unresolved tracks over 2 distinct target keys because `0xB6BD3297` occurs twice
with a skeletal channel.

## Displacement the proxy geometry explains

Sampling the vehicle-door clip `pack:/walk_right_rf_90.clip` on the 25-vertex
ambient body proxy moves its far vertices by about 35.35 m. The decomposition,
printed by `--diagnose`:

| Quantity | Value |
| -------- | ----- |
| Proxy root stored local rotation | `(0, 0, 1, 0)`, exactly 180 degrees about Z |
| Animation root rotation at the slice start | `(0.0336, -0.0001, 0, 0.9994)`, 0.025 degrees from the sample at source sample 0 |
| Applied root delta, `R_bind^-1 * R_animation` | 179.9983 degrees about Z |
| Root model position | `(0, 0, -0.031739)` -> `(0.000051, -0.000046, 0.056623)`, moved 0.0884 m |
| Furthest authored vertex from the root | 17.6777 m, the corner of the 25 m x 25 m quad |
| Predicted move, `2 * r * sin(theta / 2)` | 35.3554 m |
| Measured worst vertex move | 35.3460 m |
| Mesh centroid move | 0.0883 m |

The turn is the rig difference between the proxy and the animation, not a
decode error: the delta convention turns the whole body by the half turn the
proxy stores as its root orientation. The same rotation moves a vertex 1.8 m
from the root by 3.6 m. No offset is applied anywhere, and the prediction is
below the measured value by 0.009 m, which the per-bone matrices of the other
65 driven bones account for.

The same skeleton sampled with a second animation separates the two candidate
readings of a channel. Animation `0x0D936757` stores the proxy's own half turn as
its root rotation, and sampling it moves 0 of 25 vertices. A relative (additive)
reading would add that half turn to the reference pose and move the quad; the
absolute-local reading adds nothing, which is what the geometry does. The walk
clip stores a near-identity root rotation, and the delta then turns the body by
179.9983 degrees, which the same skinning path reports as the 35.35 m move. The
two animations therefore agree with the absolute-local reading and exclude the
relative one.

Three animations were sampled against that skeleton: `0xDFC80BC1` at `+0xA0C0`
of `0x559D556C608E3C24.zcd`, `0x0D936757` at `+0xA6F80` of
`0x199559D08BBFEF52.zcd` and `0x71512ED9` at `+0x6B9F0` of
`0xBC48F896691FA193.zcd`. The research repository lists them with their
selectors and counts under `formats/animations/`, because a key alone does not
identify an animation.

## `.zpm` motion clips

A `.zpm` dictionary stores `.motion` clips whose record keeps a key where a
`.zcd` clip keeps its path, and whose animation array holds keys without inline
animations. The decoder enumerates those clips with `ClipForm::Motion`, reports
they are not sampling eligible, and does not read the `.zcd` fields in their
place.

## Limits

| Bound | Value | Rationale |
| ----- | ----- | --------- |
| Map buckets | `u32` | Every bucket slot must address the system segment |
| Clips, animations, map nodes | the segment | The map walk uses a visited set, so a cycle is malformed and every node is bounded by the payload |
| Animation dictionaries | `u16` | The record stores the count as `u16`; the array must fit the segment |
| Tracks, blocks | `u16` | The records store both counts as `u16`; their arrays must fit the segment |
| Names | the segment | A name ends at the first NUL before the segment end |
| Decoded values | fallible allocation | A block holds four `f32` slots per track and frame; allocation failure is reported, not capped |
| Frame count | `u16` | The block header stores it as `u16` |
| Sample bit width | 32 | A class-4 sample is one unsigned integer read into a `u32`; the bit reader has no wider representation, so a wider field is malformed |

A block is decoded into four float slots per track, so `4 * tracks * frames`
values are live at once. Every block of one animation stays live until the
stitch. Tracks, blocks, slots and samples are reserved with fallible
allocation, so a payload that exceeds available memory is reported as an
allocation limit instead of aborting. Enumeration never decodes a block, and
sampling a decoded clip does not touch the resource again.

## Example

```text
lforge archive extract <archive> --enter row:<n> --row <row> --output clip.zcd
lforge archive extract <archive> --enter row:<n> --row <row> --output model.zft
animation-consumer --animation clip.zcd --model model.zft --member 0 \
    --list-clips --list-tracks --binding 0 --time 0,0.5,1.0 --render out \
    --compare --diagnose
```

`--time` is clip-local seconds. `--binding` is required when the clip binds more
than one animation, and `--dump-samples` writes every stored sample of the
source timeline with the clip-local time each maps to, so a second decoder can
be checked against it.

`--system-length` supplies the model's system-segment length when the
system/graphics boundary is ambiguous from the bytes alone; the archive layer
knows the exact boundary.

## Verification

The decoded samples are checked against a second implementation of the same
format notes rather than against the Rust decoder alone. That reader is
`tools/animations/` in the research repository: it decodes blocks, the index
table and every channel class in Python, stitches blocks itself, and shares no
code with this workspace. `animation-consumer --dump-samples` writes every stored
sample of a source timeline, and the Python checker compares it component by
component:

| Animation | Samples | Tracks | Components compared | Worst deviation |
| --------- | ------- | ------ | ------------------- | --------------- |
| 142-frame, 1 block | 142 | 143 | 74,692 | 2.230e-05 |
| 1,023-frame, 2 blocks | 1,023 | 147 | 552,420 | 2.302e-05 |

The only components above 1e-05 are reconstructed fourth quaternion components
near zero, where `sqrt(1 - x^2 - y^2 - z^2)` is ill-conditioned: the largest
such component shifts the orientation by 0.0026 degrees. Bone rotation channels
show no consecutive step above 90 degrees on the 142-frame animation (largest
53.99 degrees at 30 Hz). The 1,023-frame animation jumps on six rotation tracks
at ten indices, all multiples of 93 of its 1,023 samples. Eleven segments of one
take bank is the cheapest reading of that pattern; no stored field names a
segment, so it stays an interpretation. The source timeline is delivered whole,
without segments, offsets or smoothing, and a caller that samples across one of
those indices gets the snap.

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
