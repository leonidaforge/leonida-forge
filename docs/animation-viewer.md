# Animation Viewer and native playback

The Animation Viewer inspects a native clip dictionary and plays one binding of
one clip against a model or a skeleton. Native playback inside the Model Viewer
runs the same code.

The decode and the sampling layer are described in
[animation.md](animation.md). This page covers the windows, the controls and the
state that ties them together.

## Three entry points, one implementation

| Entry point | Opened from | What it owns |
| ----------- | ----------- | ------------ |
| Animation Viewer | An animation dictionary row in the explorer | Its own window, its own picker, its own playback panel and its own viewport |
| Model Viewer animation workflow | The `Animate` button of a loaded model | The model's existing viewport, geometry, materials, textures and skeleton, plus a picker and a panel |
| Drawable Dictionary Viewer | The `Animate` button of a displayed member | The member's viewport and skeleton, plus a picker and a panel |

Each holds the same two entities. `AnimationPicker` decodes a dictionary and
selects a clip binding. `PlaybackPanel` owns the session, the clock, the timeline
and the pose it pushes into a viewport. No window reimplements another's half,
and no window owns a second clock, sampler or session.

## Opening a dictionary

A row whose declared type is 67 (`zcd` clip dictionary) or 70 (`zpm` motion
dictionary) opens the Animation Viewer. The viewer verifies the structure itself
and reports what it found, so a mislabelled row still shows its clips or its
refusal.

A file whose only claim is a `.zcd` or `.zpm` extension is decoded in the
background first. A valid dictionary opens in the viewer. Anything else falls
back to the Binary Inspector, so an extension alone cannot hide a payload from
the byte view.

## Window layout

| Region | Width | Content |
| ------ | ----- | ------- |
| Header | full | Dictionary name, canonical resource path, native type, key, clip and animation counts, structural completeness, page layout, decoder issues, `Copy Path` |
| Sidebar | 330 px | Clip browser and binding list |
| Centre | rest | The viewport once a target is attached, otherwise a short instruction |
| Right panel | 370 px | `TARGET`, `SOURCE`, `BINDING`, `PLAYBACK` and `TRACKS` |
| Status bar | full | Renderer adapter and backend, playback state, speed, loop, sample rule |

The header prints `native page layout` when the resource's own page table gave
the system segment boundary, and `inferred boundary` when the boundary came from
the byte heuristic. The two are not the same claim, so they do not share a word.

## Clip browser

The sidebar lists every clip record of the dictionary: name, form (`Path` or
`Motion`), stored duration and binding count. The clip list decodes no source
animation. A source animation is decoded only when a binding is selected.

The filter matches clip names and keys.

Selecting a clip lists its bindings, one row each, with the source record offset,
the stored start and end time, the rate and the clip duration they produce. Once
a binding is decoded the `SOURCE` line adds its sample count, duration and track
count, and the slice line adds the stored samples it spans.

### Binding selection is explicit

A clip that binds several animations does not pick one. Every binding is listed
and the viewer waits. A clip with exactly one sampleable binding selects it and
says so: `one sampleable binding, selected automatically`. A binding that names
no decodable animation is listed with its reason and cannot be played.

Nothing in the viewer guesses a binding from a key, a name or a duration. On the
van dictionary two dictionaries hold the key `0x71512ED9` as records of 469 and
38 frames, so a key is not an identity and the viewer never treats it as one.

## Source time and clip time

Three separate quantities appear on screen, and confusing them is the easiest
mistake to make with this data.

| Quantity | Where it is shown | Meaning |
| -------- | ----------------- | ------- |
| Clip time | Playback status line, timeline | Seconds from the start of the selected binding |
| Source time | `SOURCE` line, sample readout | Seconds into the shared native animation timeline |
| Stored sample | Step buttons, sample readout, track readout | The stored sample the pose was evaluated from |

and one further multiplier:

| Quantity | Where it is shown | Meaning |
| -------- | ----------------- | ------- |
| Binding rate | `SOURCE` line | Source seconds per clip second, taken from the binding |
| Speed | `Speed` buttons | User playback multiplier, offered from 0.25x to 2.0x, accepted from 0.05 to 8.0 |

The clock never applies the binding rate. The sampler applies it when it maps
clip time onto the source timeline. Applying it in both places would multiply it
twice.

`SOURCE` shows the arithmetic for the selected binding, for example:

```text
SOURCE . BINDING 0
4.700000 s at rate 1.000000 . 4.700000 s of clip time
142 sample(s) . 0.033333 s apart . 30.000 Hz . 143 track(s) . 1 block(s)
```

## Compression and timing diagnostics

`SOURCE` reports what the decoder read from the block records, not an estimate:

- The declared duration, the binding rate and the resulting clip time span.
- The stored sample count, the sample interval and the frequency it implies.
- The track count and the block count.
- `timing consistent` when the blocks stitch to the declared frame count, or
  `timing inconsistent` when they do not.
- The frame count of each block, as `[142]` or `[512, 512]`.
- The channel class histogram over all blocks, as `class 0 x4, class 1 x8`.

A multi-block animation repeats one frame at each block join. The decoder drops
the repeat, so the histogram and the frame counts together explain why
`sum(blocks) - (blocks - 1)` is the frame count.

## Track inspector

`TRACKS` lists every track of the decoded source: index, channel name, channel
key, target identifier, the shape of its stored values and its resolution state
against the attached skeleton. The state is `bone <index> <name>` for a resolved
track, `unresolved, ambiguous or not skeletal` otherwise, and `no target
attached` when nothing is attached.

The filter matches the index, the target key, the channel key, the channel name
and the bone name. Selecting a track reads two numbers and names which rule
produced the second one:

```text
track 12 . stored sample 113 at 3.766667 s: quaternion [0.998, ...] .
applied rotation (0.99996, 0.00008, 0.00790, 0.00000) translation (0.00000, 0.00000, 0.00000) .
stored rule: nearest stored sample
```

The first value is the stored sample the evaluation started from. The `applied`
value is the local delta the sampled pose holds, read from the pose the viewport
received, so it is the number the renderer used and not a second interpolation
computed in the inspector. A track that resolved to no bone says `applied to no
bone`, and under the smooth rule the line ends with `smooth rule: generic
interpolation between stored samples, not native playback`.

## Attaching a target

`TARGET` takes a model or skeleton path and an optional dictionary member index
for a drawable dictionary. `Attach` loads it and builds the session. `Detach`
removes it and restores authored rendering.

A model or a skeleton is enough. Attaching shows the skeleton overlay and hides
the meshes, so the viewer starts in skeleton-only mode. The 596-bone reference
model carries a 25-vertex proxy instead of a body, and drawing it first would
only hide the bones; the display bar turns the geometry on.

The attached line reports the name, the bone count and the root count, and the
resource identity beneath it. A resource with no skeleton is refused with `the
resource carries no skeleton, so it cannot drive animation poses`.

## Display modes

Three modes cover the combinations the viewer needs, and a bar above the
viewport selects them:

| Button | Meshes | Skeleton overlay | Use |
| ------ | ------ | ---------------- | --- |
| `Skeleton` | hidden | shown | Bone-by-bone inspection, the default |
| `Geometry` | shown | hidden | The skinned model on its own |
| `Geometry + Skeleton` | shown | shown | Geometry with the bones over it |

A mode is two visibility writes and nothing else. Switching keeps the selected
clip, the binding, the playhead, the sampled pose, the camera and the per-mesh
visibility choices, because none of them is touched. The pose the viewport holds
is the same pose before and after the switch.

A target with a skeleton and no mesh reports `This target carries no mesh
geometry; only the skeleton can be shown.` and leaves the two geometry buttons
disabled. That is the case for a skeleton-only resource, and it does not stop
playback.

`Reset View` frames what is drawn. In `Skeleton` mode only the animated bone
positions contribute, so a proxy mesh several times larger than the skeleton
cannot decide the framing. In the geometry modes the visible geometry
contributes too, and with the overlay on the bones stay in frame as well.
After `Detach` the framing returns to the authored geometry.

Order does not matter. A clip selected before a target exists is rebuilt when the
target arrives, and a target attached first is used as soon as a clip is chosen.

## Binding diagnostics

`BINDING` counts what the attached skeleton can and cannot be driven by:

- Total tracks, split into bone rotation, bone translation and unknown channel.
- Recognised skeletal tracks, of which some resolved.
- Unresolved tracks, and the distinct target identifiers they name.
- Ambiguous targets, meaning one identifier carried by several bones. These are
  never assigned.
- Driven bones, and duplicate bone plus channel mappings.

A partial result reads:

```text
partial binding . 92 of 95 recognised skeletal track(s) resolved . 3 unresolved .
2 distinct unresolved target(s) . 0 ambiguous
```

A target that resolves nothing reports `no supported skeletal track resolves on
this target` in the error colour. The pose is still shown, because an unmatched
clip is a fact about the pair, not a failure of the viewer.

The Model Viewer repeats the same sentence under its own animation section, so a
partial binding is visible without opening the Animation Viewer.

## Playback controls

| Control | Behaviour |
| ------- | --------- |
| `Play` / `Pause` | Starts from the playhead, or stops advancing and keeps it |
| `Stop` | Returns the playhead to the clip start and stays there |
| Start glyph | Seeks to the first stored sample of the slice |
| Left and right glyphs | Step one stored sample backward or forward |
| End glyph | Seeks to the last stored sample of the slice |
| `Loop` | Wraps at the clip end instead of stopping |
| `Speed` | 0.25x, 0.5x, 1x, 1.5x, 2x, applied from the current position |
| `Stored` / `Smooth` | Nearest stored sample, or interpolation between adjacent samples |

Stepping always lands on a stored sample. From an interpolated playhead the step
goes to the neighbouring stored sample, so a step never depends on where the
interpolation happened to be. At either end the playhead stays on the first or
last stored sample and reports it.

`Smooth` uses the crate's generic interpolation policy. The format notes do not
establish native interpolation, so the panel says so under the buttons:
`Stored evaluates stored samples; Smooth interpolates with the crate's generic
policy, which is not verified native playback.`

## Timeline

The timeline is a bar with a progress fill, one tick per stored sample when the
slice holds between 2 and 120 samples, and a playhead. Clicking or dragging seeks.
A drag suspends playback and resumes it on release only when it was playing
before, so scrub-then-release does not silently start a paused clip.

## Clock behaviour

`PlaybackController` in `lforge-animation` owns the clock. It knows no window, no
renderer and no device, and every method that reads time takes it as an
argument.

Inside one playback segment the position is

```text
position = anchor_position + (now - anchor_time) * speed
```

The position is derived from the anchor on every call instead of accumulated per
frame, so a late or skipped frame cannot change the playback rate, and a pause
and resume pair does not drift.

- A speed change anchors at the new speed and keeps the logical position.
- A seek while playing moves the anchor with the playhead.
- A non-looping clip that reaches its end enters `Ended`, keeps the final pose on
  screen and stops the clock. `Play` from there restarts at the clip start.
- A looping clip wraps with one `rem_euclid`, so a long stall cannot walk the
  playhead loop by loop.
- A zero-length clip enters `Ended` immediately and the panel explains why.

## Scheduling and lifecycle

The panel requests animation frames only while the session is playing. A paused,
stopped, ended or unloaded panel renders when something else redraws the
window and does nothing in between: no sampling, no pose upload, no frame
request. A camera drag or a visibility toggle may legitimately request a frame,
because those change the picture rather than the pose.

Sampling and upload are throttled to one per 8 ms. The throttle does not quantise
the clock; it only stops a burst of unrelated redraws from sampling the same
instant again.

Source decoding is bounded the same way the dictionary member loads are. The
picker runs one decode and keeps at most one waiting request; a newer selection
replaces the waiting one and cancels the running one, so a click burst cannot
spawn a decoder per click. The picker prints `N source decode(s) requested` with
`one running, one waiting` while that is the case.

A picker selection carries a generation. A slower background decode that
finishes after a newer selection cannot replace it, and a new clip resets the
playhead to the new clip start and displays its first valid pose, so a pose from
an unrelated binding cannot survive the change.

Both windows show the work they did, so the idle claim is observable rather than
asserted. The playback panel prints:

```text
work: 1 session build(s) . 12 sample(s) . 12 upload(s) . 10 frame request(s)
```

The Animation Viewer's status bar adds what the viewport and the render thread
did:

```text
24 frame(s) submitted, 24 completed . 1 scene upload(s), 24 pose update(s)
```

One scene upload for any number of frames is the immutable-geometry claim in one
line: the geometry is uploaded when the render thread starts, and a playback
frame rewrites only the joint matrices and the bone positions.

Closing the Animation Viewer sets its cancel flag, so an in-flight dictionary
load stops instead of holding the window alive.

## Drawable Dictionary playback

The Drawable Dictionary Viewer hosts the same picker and the same panel. Its
`Animate` button closes like the Model Viewer's, and the displayed member is the
target:

- A member with a skeleton gets the full workflow: attach an animation resource,
  choose a clip, choose a binding, inspect the binding diagnostics, play, and
  exit back to the authored member.
- A member without a skeleton says `This member carries no skeleton, so no native
  animation can pose it. The member stays inspectable as a static model.`
- A member whose geometry influences are rejected still animates its skeleton,
  because the pose and the skinning request are separate: the unnormalised
  primitive stays authored and only a verified primitive is drawn skinned.

A session belongs to one member. Selecting another member releases the pose,
drops the session, invalidates the member generation and clears the binding
diagnostics before the replacement member is attached, so no sampler built for
one member's bones can outlive it. A clip synchronised for a member that has
since been replaced is dropped rather than rebound to the new skeleton; the user
selects a binding again.

`Hide Animation` closes the section and restores the authored member.
`Exit Animation` removes the clip and the pose but keeps the section open.

## Pose ownership

While an animation owns the pose the Model Viewer's manual pose controls refuse
to move a bone and print `An animation owns the pose. Exit Animation before
posing manually.` Two writers to one pose would make the animation and the
manual edit fight over the same bone.

`Stop` and `Exit Animation` are different:

- `Stop` returns to the first sample and keeps the animation attached.
- `Exit Animation` removes the clip, removes the pose and restores authored
  rendering.

`Hide Animation` closes the workflow and clears the clip, so the model returns to
its authored state.

## What the viewer does not do

- `.zpm` motion clips are enumerated with form `Motion` and are not sampleable.
  The viewer lists them and says that no clip in the dictionary can be played.
- `.zas`, `.zmmd` and `.zad` rows are not opened by the Animation Viewer.
- Nothing blends two bindings, two clips or two sources. One session samples one
  binding.
- Smooth interpolation is a caller policy, not a native statement.
- Root motion is not separated from bone motion.
- Deformation is explicit-only. A primitive whose weight stream is rejected is
  not deformed, and with no deformable primitive the geometry stays authored
  while the skeleton still animates.

## Verification

Automated checks and the manual script live beside this page:

- `cargo test --workspace` covers the clock, the session, the picker, the decode
  queue, the display modes and the member ownership without a GPU, a window or a
  game install.
- The ignored tests in `apps/desktop/src/files/animation.rs` run the decoder, the
  session and the skinning path on real resources. They print the numbers this
  page quotes.
- [manual-acceptance.md](manual-acceptance.md) lists the resources and the
  expected results for a hand check.

### Verified reference records

The three bindings of `pack:/walk_right_rf_90.clip` in
`anim.rpf!159!100` were decoded and bound through the desktop session:

| Binding | Record | Rate | Clip | Source | Samples | Interval | Slice | Tracks resolved |
| ------- | ------ | ---- | ---- | ------ | ------- | -------- | ----- | --------------- |
| 0 | `0xDFC80BC1` at `+0xA0C0` | 1.000000 | 1.833333 s | 4.700000 s | 142 | 0.033333 s | 86..=141 | 92 of 95 recognised, 65 bones |
| 1 | `0x0D936757` at `+0xA130` | 1.018182 | 1.833333 s | 4.800000 s | 73 | 0.066667 s | 44..=72 | 6 of 6 |
| 2 | `0x3848BCC5` at `+0xA1A0` | 1.036364 | 1.833333 s | 4.900000 s | 50 | 0.100000 s | 30..=49 | 38 of 38 |

Two points are worth remembering. The rate is the binding's and the sampler
applies it once, so all three bindings cover the same 1.833333 s of clip time
over different source spans. And a key is not an identity: `0x0D936757` is a
73-sample record at `+0xA130` here and a 522-sample record at `+0xA6F80` in
`anim.rpf!159!140`, so a decoded source is always identified by its resource and
record offset.
