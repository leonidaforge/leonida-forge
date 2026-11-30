# Manual acceptance: drawable dictionaries, fragments and skeletons

This page lists the resources and expected results to check the model features by
hand. It is written for the maintainer: every resource is named by the canonical
path the application itself shows, and the native row chain follows in
parentheses as the technical fallback.

## Build and launch

| Item               | Value                                                                                                         |
| ------------------ | ------------------------------------------------------------------------------------------------------------- |
| Checkout           | `E:\source\leonidaforge\leonida-forge`                                                                        |
| Release executable | `target\release\leonida-forge.exe` under that checkout                                                        |
| Game root          | `D:\GTA VI` (read only)                                                                                       |
| Texture stores     | `D:\GTA VI\data\ttdb`                                                                                         |

Build it with `cargo build --release -p lforge-desktop`; the binary is the
`leonida-forge` target, not the `lforge` command-line tool beside it.

Launch the executable, set the game root when asked, then open the root archive
listed for a resource and descend into the nested archives it names.

## How a resource is named

Every resource below is given by its canonical path, which is the string the
application itself shows: the **Resource path** line of the window and of the
inspector. It is the root file name, then the stored entry name of each archive
on the way down, separated by `!`. A component the name index resolves is a
relative path such as `levels/americas/props/furniture/am_ornaments.rpf`; a
component it does not resolve stays the stored key, such as
`0x0781E13426B493CF.zft`.

The row chain is the same resource in native row numbers,
`<archive>!<row>!<row>`. Every intermediate row is a nested RPF9 archive declared
type 0. The chains are the fallback for a reader holding only a table of
contents, and they are what the automated harnesses use.

Beside the path, each window prints a **Resource identity** line: the same chain
with every component spelled `hash64:0x…` (64-bit key) or `key32:0x…` (32-bit
key) instead of a name. The identity is what decides whether two paths name the
same entry, so it is the line to compare if a name ever looks wrong.

| Resource              | Canonical path                                                                          | Row chain                                        | Type |
| --------------------- | --------------------------------------------------------------------------------------- | ------------------------------------------------ | ---- |
| Tarot deck            | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x00F3FFFF0AB33AD1.zft`     | `levels.rpf!5!0`                                 | 3    |
| Candlestick           | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x018C79492CD36803.zft`     | `levels.rpf!5!1`                                 | 3    |
| Peacock taxidermy     | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft`     | `levels.rpf!5!8`                                 | 3    |
| Fish trophy           | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0xC85CCB1C0FC2F172.zdr`     | `levels.rpf!5!252`                               | 2    |
| Weapon bolt           | `data.rpf!0x98531060A2A91C59.rpf!0x00C111CBBAA1A730.zft`                                | `data.rpf!26!9`                                  | 3    |
| Dominator9            | `levels.rpf!0x02CFAA745D57428E.rpf!0x072F7B96A28A3A97.zft`                              | `levels.rpf!21!85`                               | 3    |
| Rabbit                | `packs.rpf!0x7966580C5FE53CBD.rpf!0x006B6DFC5EEB3E19.zft`                               | `packs.rpf!26!0`                                 | 3    |
| Ambient female body   | `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft`                               | `packs.rpf!26!255`                               | 3    |
| Tow cable             | `levels.rpf!0x9FE32804F90C0083.rpf!0x444AD46F47782C34.zft`                              | `levels.rpf!1240!14`                             | 3    |
| Bowtie dictionary     | `packs.rpf!0x436BC7C5DE075758.rpf!0x03DFE5C59D87AD52.zdd`                               | `packs.rpf!9!5`                                  | 4    |
| Four-member dictionary | `data.rpf!0x3C114BBB8762BF75.rpf!0x431780D43EF7212A.zdd`                               | `data.rpf!7!0`                                   | 4    |
| Thirteen-member dictionary | `core_restofworld.rpf!0xD21145C64ADDC0C8.rpf!0xA88ED48FAFB24C23.zdd`                | `pack/core_restofworld/core_restofworld.rpf!6!0` | 4    |
| Eighty-three-member dictionary | `data.rpf!0xD21145C64ADDC0C8.rpf!0xC6B6835BA02FDFAD.zdd`                          | `data.rpf!31!6`                                  | 4    |
| One-hundred-and-eight-member dictionary | `data.rpf!0xD21145C64ADDC0C8.rpf!0xF073FD9111A4FB6E.zdd`                     | `data.rpf!31!8`                                  | 4    |
| Texture dictionary    | `data.rpf!0x06D66D6DB5BFA8C1.rpf!0x017D774086E5C6BE.ztd`                                | `data.rpf!1!0`                                   | 5    |
| Reference clip dictionary | `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0x559D556C608E3C24.zcd`         | `anim.rpf!159!100`                               | 67   |
| Van exit dictionary  | `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0x199559D08BBFEF52.zcd`            | `anim.rpf!159!140`                               | 67   |
| Two-block dictionary | `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0xBC48F896691FA193.zcd`            | `anim.rpf!159!180`                               | 67   |
| Jump motion dictionary | `anim.rpf!anim/motions/gameplay/traversal/generic/jump.rpf!0xE4CFCAA3A1A454D6.zpm`     | `anim.rpf!2!0`                                   | 70   |
| PSIN metadata sample  | `data.rpf!0x006DD6C9.zmt`                                                               | `data.rpf!41`                                    | 11   |
| RBF0 metadata sample  | `data.rpf!data/ui/loose/helpDataset_core.zmt`                                            | `data.rpf!100`                                   | 11   |

To reach a resource, open the root archive named first, then descend through the
components in order. Components that are names are folders and archive files in
the explorer; components that are stored keys are the labels of the rows that
hold them. Nested archives list every row flat, so a key after them is one entry
in that list. A top-level archive groups its rows into the folders a verified
relative path describes, and lists every other row under `Unnamed Entries`; a
key that stands alone after the root, such as `0x006DD6C9.zmt`, is one of those
unnamed rows. A path such as `data/ui/loose/helpDataset_core.zmt` is three
folders down from the root.

## Drawable dictionaries

All four are declared type 4 (`zdd`) and open in the **drawable dictionary
viewer**: a member list plus a viewport for the selected member.

| Dictionary            | Canonical path                                                    | Row chain                                        | Type | Members | Page map  | First member                            |
| --------------------- | ----------------------------------------------------------------- | ------------------------------------------------ | ---- | ------: | --------- | --------------------------------------- |
| Four members          | `data.rpf!0x3C114BBB8762BF75.rpf!0x431780D43EF7212A.zdd`           | `data.rpf!7!0`                                   | 4 (`zdd`) |       4 | `0x5f70`  | `farlod_structures_01.#dr`              |
| Thirteen members      | `core_restofworld.rpf!0xD21145C64ADDC0C8.rpf!0xA88ED48FAFB24C23.zdd` | `pack/core_restofworld/core_restofworld.rpf!6!0` | 4 (`zdd`) |      13 | `0x7860`  | `ptfx_model_gore_bone_02.#dr`           |
| Eighty-three members  | `data.rpf!0xD21145C64ADDC0C8.rpf!0xC6B6835BA02FDFAD.zdd`           | `data.rpf!31!6`                                  | 4 (`zdd`) |      83 | `0x314e0` | `ptfx_model_leaf_palm_01.#dr`           |
| One hundred and eight | `data.rpf!0xD21145C64ADDC0C8.rpf!0xF073FD9111A4FB6E.zdd`           | `data.rpf!31!8`                                  | 4 (`zdd`) |     108 | `0x3f810` | `ptfx_model_debris_glass_bottle_01.#dr` |

Expected for every member row: a name, a name hash, and the state `drawable`.
A member that fails to decode shows its reason instead of a scene, and the other
members stay usable.

Expected for the first member of each dictionary, decoded with the shared
texture stores:

| Dictionary            | Vertices | Triangles | Meshes | Materials | Bindings (resolved) | Geometry | Textures                             |
| --------------------- | -------: | --------: | -----: | --------: | ------------------: | -------- | ------------------------------------ |
| Four                  |   15,794 |    19,079 |      1 |         1 |               0 (0) | Complete | NotReferenced                        |
| Thirteen              |      254 |       375 |      1 |         1 |               4 (2) | Complete | Partial (1 material uses a fallback) |
| Eighty-three          |       34 |        32 |      1 |         1 |               4 (3) | Complete | Partial (1 material uses a fallback) |
| One hundred and eight |      229 |       198 |      1 |         1 |               4 (2) | Complete | Partial (1 material uses a fallback) |

The missing textures are absent from the shared store, not from the resource:
the diagnostics name each unresolved reference.

Switch rapidly between members. At most one member load runs at a time and at
most one selection waits behind it, so the viewer shows the last member selected
and never an earlier one.

## Fragments

All are declared type 3 (`zft`) and open in the **model viewer** with a component
panel. Each holds one component, and the panel's header reads
`DRAWABLE CONTENTS · 1 COMPONENT(S) · N MESH(ES)`.

| Fragment          | Canonical path                                                                       | Row chain         | Type | Member drawable                   | Split    | Component            | Scene                                                                                  |
| ----------------- | ------------------------------------------------------------------------------------ | ----------------- | ---- | --------------------------------- | -------- | -------------------- | -------------------------------------------------------------------------------------- |
| Tarot deck        | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x00F3FFFF0AB33AD1.zft`   | `levels.rpf!5!0`  | 3 (`zft`) | `prop_am_card_tarot_deck_01a.#ft` | `0x1980` | 1 mesh, 1 primitive  | 88 vertices, 76 triangles, 1 material, 3 textures, 4 bindings (3 resolved)             |
| Candlestick       | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x018C79492CD36803.zft`   | `levels.rpf!5!1`  | 3 (`zft`) | `prop_am_candlestick_02a.#ft`     | `0x3cc0` | 1 mesh, 2 primitives | 927 vertices, 1,232 triangles, 2 materials, 6 textures, 10 bindings (10 resolved)      |
| Weapon bolt       | `data.rpf!0x98531060A2A91C59.rpf!0x00C111CBBAA1A730.zft`                              | `data.rpf!26!9`   | 3 (`zft`) | `w_sg_goodwin_01_bolt_01_mid.#ft` | `0x1c30` | 1 mesh, 1 primitive  | 620 vertices, 372 triangles, 1 material, 3 textures, 4 bindings (3 resolved)           |
| Peacock taxidermy | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft`   | `levels.rpf!5!8`  | 3 (`zft`) | `mint_peacock_taxidermy_01.#ft`   | `0xbbc0` | 1 mesh, 4 primitives | 41,613 vertices, 45,132 triangles, 4 materials, 16 textures, 19 bindings (16 resolved) |

Expected completeness for all four: geometry `Complete`, and textures `Complete`
when every binding resolves, `Partial` with the count of materials that fall back
otherwise. Each fragment root reports `3 unexplained root pointer(s)`, which is
the documented state of the three root slots whose meaning is not established;
the panel lists them as such and does not invent components for them.

The peacock is the regression sample for the classification rule: its root also
reads as a resource-level drawable, so the member name decides and the note
`the root also reads as a resource-level drawable; the member name selected the
fragment interpretation` appears with the model notes.

## Skeletons

A drawable whose header carries a skeleton shows a **Skeleton** section with a
`skeleton-toggle`, a `bone-hierarchy` list, a filter field (placeholder
`Filter bones, indices, keys`) and a `bone-metadata` list. The overlay stays off
until the toggle is pressed, and pressing it re-reads no resource.

| Resource          | Canonical path                                                                     | Row chain          | Type | Member drawable                   | Bones | Roots | Depth |
| ----------------- | ---------------------------------------------------------------------------------- | ------------------ | ---- | --------------------------------- | ----: | ----: | ----: |
| Tarot deck        | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x00F3FFFF0AB33AD1.zft` | `levels.rpf!5!0`   | 3 (`zft`) | `prop_am_card_tarot_deck_01a.#ft` |     3 |     1 |     3 |
| Weapon bolt       | `data.rpf!0x98531060A2A91C59.rpf!0x00C111CBBAA1A730.zft`                            | `data.rpf!26!9`    | 3 (`zft`) | `w_sg_goodwin_01_bolt_01_mid.#ft` |     3 |     1 |     3 |
| Candlestick       | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x018C79492CD36803.zft` | `levels.rpf!5!1`   | 3 (`zft`) | `prop_am_candlestick_02a.#ft`     |     4 |     1 |     4 |
| Peacock taxidermy | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft` | `levels.rpf!5!8`   | 3 (`zft`) | `mint_peacock_taxidermy_01.#ft`   |    10 |     1 |    10 |
| Dominator model   | `levels.rpf!0x02CFAA745D57428E.rpf!0x072F7B96A28A3A97.zft`                          | `levels.rpf!21!85` | 3 (`zft`) | `dominator9_hi.#ft`               |   386 |     1 |    19 |
| Many roots        | `packs.rpf!0x7966580C5FE53CBD.rpf!0x006B6DFC5EEB3E19.zft`                            | `packs.rpf!26!0`   | 3 (`zft`) | `crm_rabbit_marsh_m_00.#ft`       |    98 |    10 |    15 |
| Largest in the census | `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft`                        | `packs.rpf!26!255` | 3 (`zft`) | `ambient_femalebody.#ft`          |   596 |    16 |    24 |

The four small fragments report `complete` associations. Their vertex space is
reported as `authored geometry matches bounds` for the candlestick (2 of 2 boxes)
and the peacock (4 of 4); the tarot and bolt records declare no per-geometry box,
so they report `unverified`. The dominator sample declares boxes for all 37 of
its geometries and they match, worst delta `7.4e-5`, but its associations are
`partial`, so its placement line stays `unverified` and names the association.
The two large pack resources declare no box, so no panel line names their space.

The largest resource is a fragment, not a dictionary member: its row is declared
type 3 (`zft`), and the notice names the member drawable `ambient_femalebody.#ft`
whose skeleton it holds. It is the sample for reaching bones past the old row
caps: filter a leaf name and the 596 rows scroll to it.

## Posing a skeleton

A resource whose influences decode shows a **POSE** section under the skeleton
list. Its header reads `N of M primitive(s) deform; K bone(s)` and then
`reference pose` or `edited pose`; an inferred association adds
`(I inferred single-bone excluded)` or `included`. `Pose Mode` enters the session.
The section then
offers `authored` and `posed`, `Influence View`, six rotation buttons, six
translation buttons, `Reset Bone` and `Reset Pose`.

Conventions, the same in the CPU reference, the shader and the buttons:

- A rotation button adds 5 degrees about the named axis **of the bone's own
  space**, applied after the stored local rotation. It is not a model-space or
  parent-space axis.
- A translation button adds 0.05 m along the named axis **in the parent's
  space**, the space the stored local translation lives in.
- Euler order for the three buttons is XYZ, and each angle wraps to
  `-180..180`.
- Scale is not offered. A bone with non-identity scale is refused, not
  approximated.
- Nothing is persisted: closing the window discards the pose.

The release executable is
`E:\source\leonidaforge\leonida-forge\target\release\leonida-forge.exe`, built
from that checkout with `cargo build --release -p lforge-desktop`.

None of the five verified poses below changes under the new default: every one of
them is a decoded association. The inferred class has its own section after the
weighted cases.

### Peacock, weighted deformation

`levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft`
(row chain `levels.rpf!5!8`), declared type 3,
`mint_peacock_taxidermy_01.#ft`. Ten bones, one root, depth 10, four primitives,
41,613 vertices, all four deformable.

| Step | Expected |
| ---- | -------- |
| Press `Pose Mode` | `4 of 4 primitive(s) deform; 10 bone(s)`, `reference pose`, mesh unchanged |
| Select `Tail_01` (index 4), press `Rotate Z+` eight times | bone line reads `0 0 40`, label `edited pose`, tail fans out; worst vertex displacement 1.19 m |
| Count the moved geometry | 31,480 of 41,613 vertices move. Primitive 0 (2,685 vertices, one bone) does not move; primitive 3 (25,456 vertices, seven bones) moves 24,496 of them; the pedestal, legs and floor stay |
| Press `Influence View` | tail shaded orange to yellow by weight (0.906 and 0.094 on the first vertex), unweighted geometry neutral grey, display switches to `posed` |
| Select a bone no vertex references, for example `bone 9` | the influence view shows no highlighted geometry; the section still reads `edited pose` |
| Press `authored` | authored mesh returns, skeleton overlay keeps the edited pose, label `edited pose` |
| Press `posed` | the deformation returns |
| Press `Reset Bone` | tail returns to reference, label `reference pose` |
| Press `Reset Pose` | every delta clears, label `reference pose` |
| Press `Reset View` after a large rotation | camera frames the deformed geometry, not the authored one |
| Press `Exit Pose` | authored mesh and reference skeleton return; the section keeps only its header |
| Press `Pose Mode` again | `reference pose`: the discarded pose does not come back |

### Candlestick, single-influence deformation

`levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x018C79492CD36803.zft`
(row chain `levels.rpf!5!1`), declared type 3, `prop_am_candlestick_02a.#ft`.
Four bones, one root, two primitives, 927 vertices, both deformable, both
single-influence, both whole-primitive rigid.

| Step | Expected |
| ---- | -------- |
| Press `Pose Mode`, select `Candle` (index 3), press `Rotate Z+` twelve times | bone line reads `0 0 60` |
| Count the moved geometry | 139 of 927 vertices move, by at most 0.0182 m; the 139-vertex primitive is bound to `Candle` and turns as one piece |
| Check the other primitive | the 788-vertex primitive is bound to bone 2 and does not move at all |
| Press `Reset Bone` | both primitives return to the authored shape |

The earlier acceptance page called all 788 vertices affected. That was the
primitive's size, not the moved count; the measurement above replaces it.

### Dominator9, partial support on a 386-bone skeleton

`levels.rpf!0x02CFAA745D57428E.rpf!0x072F7B96A28A3A97.zft` (row chain
`levels.rpf!21!85`), declared type 3, `dominator9_hi.#ft`. 386 bones, one root,
depth 19, three meshes and 37 primitives, of which 29 deform (91,466 vertices).
The eight that do not deform declare no usable influence attribute and stay on
the authored path. The highest active bone index is 385, one below the bone
count.

| Step | Expected |
| ---- | -------- |
| Press `Pose Mode` | `29 of 37 primitive(s) deform; 386 bone(s)` |
| Select `wing_rf` (index 372), press `Rotate Z+` five times | bone line reads `0 0 25` |
| Count the moved geometry | 2,077 vertices move: 1,840 of mesh 1 primitive 0 and 237 of mesh 1 primitive 4, worst 0.304 m |
| Check propagation | the only other moved bone is 372's child; the other 384 bones keep their transform |
| Press `Reset Bone` | every primitive returns to the authored shape |

The bone name is reported, not interpreted: nothing here claims the part is a
door, a wheel or a suspension element.

### Large skeleton and multiple roots

| Resource | Canonical path | Skeleton | Step | Expected |
| -------- | -------------- | -------- | ---- | -------- |
| Ambient female body | `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` (row chain `packs.rpf!26!255`), type 3, `ambient_femalebody.#ft` | 596 bones, 16 roots, depth 24 | `Pose Mode`, select `SKEL_ROOT` (index 0), `Rotate Z+` six times | `1 of 1 primitive(s) deform; 596 bone(s)`; 572 bones move and 24 do not, all 24 under the other 15 roots; the single 25-vertex primitive moves 9.15 m |
| Rabbit | `packs.rpf!0x7966580C5FE53CBD.rpf!0x006B6DFC5EEB3E19.zft` (row chain `packs.rpf!26!0`), type 3, `crm_rabbit_marsh_m_00.#ft` | 98 bones, 10 roots, depth 15 | `Pose Mode`, select `SKEL_ROOT` (index 0), `Rotate Z+` six times | 81 bones move, the 17 bones under the other nine roots keep their transforms, and the 25-vertex primitive moves 9.17 m |

Both resources are fragments whose decoded LOD-0 member drawable holds one
25-vertex primitive bound to the root bone, so they verify pose propagation and
root independence rather than weighted character skinning. The 596-bone skeleton
uploads and renders, which is what the matrix buffer has to carry; the geometry
does not exercise it. The weighted large-skeleton case is the dominator above.

### Inferred single-bone associations are opt-in

`levels.rpf!0x9FE32804F90C0083.rpf!0x444AD46F47782C34.zft` (row chain
`levels.rpf!1240!14`) is `coastguard_base_towcable.#ft`: one bone, one root, two
primitives and 150 vertices. Its declaration table is
`[0,1,2,3,4,11,12,13,14,15,17]`, so it stores a tangent stream and **no** weight or
index attribute. The two primitives are associated with the only bone by
inference.

| Step | Expected |
| ---- | -------- |
| Press `Pose Mode` | `0 of 2 primitive(s) deform (2 inferred single-bone excluded); 1 bone(s)` |
| Select `SKEL_ROOT` (index 0), press `Rotate Z+` six times | the mesh does not move; the label reads `edited pose` |
| Read the panel line under the toggle | `2 primitive(s) stay authored: their single-bone association is inferred, not verified` |
| Press `Single-bone excluded` | the toggle reads `Single-bone included`, the header reads `2 of 2 primitive(s) deform (2 inferred single-bone included)`, and the cable now follows the bone: 150 of 150 vertices move, worst 1.66 m |
| Press `Influence View` | the cable is shaded yellow at full weight, which is what an inferred single influence holds |
| Press `Single-bone included` again | the mesh returns to the authored pose and the header returns to `0 of 2` |
| Press `Reset Bone`, then `Exit Pose`, then `Pose Mode` | the reference pose each time, and the policy returns to excluded, because the session is new |

The same geometry is the declaration-parser sample for tangents: the old reader
stopped after slot 4 and never saw slot 11, so it decoded the mesh without
tangents. The posed render now matches the CPU-deformed reference to 1 pixel of
630,000.

### Weighted data the decoder rejects

`packs.rpf!0x436BC7C5DE075758.rpf!0x03DFE5C59D87AD52.zdd` (row chain
`packs.rpf!9!5`) is a one-member drawable dictionary; member 0 is
`neckwearbowtie_mr1_000_regular_t_un_high_full.#dr` with 69 bones, 69 roots and
one 125-vertex primitive with four influences on 12 bones. Its four stored
weights total 254 rather than 255 or 127, which are the two denominators the
format establishes, so the primitive is reported as unnormalised and is not
deformed. The four weights read 1.0000 because the decoder divides by the total
it observed; the status, not the sum, is what refuses the deformation.

| Step | Expected |
| ---- | -------- |
| Open the dictionary, select member 0 | skeleton section reads `69 BONE(S) · 69 ROOT(S) · DEPTH 1`; no POSE section appears |
| Read the diagnostics | one line names the unnormalised blend weights and the total it observed (254) |
| Toggle the skeleton | bones render at the reference pose; the mesh stays authored |

A dictionary member carries its own skeleton and its own viewport. Selecting a
different member replaces the viewport, and a new viewport starts with pose mode
off, so a pose cannot survive a member switch. This dictionary has one member,
so the replacement path is covered by the unit test of `Viewport` construction
and by the model viewer, not by switching inside this dictionary.

### Lifecycle checks

| Check | Expected |
| ----- | -------- |
| Hold a rotation button down on the peacock | the last step is what renders; no queued backlog, no growing delay, no reload |
| Change the selected bone repeatedly in the influence view | the colours follow the new bone without a resource reload or a geometry upload |
| Hide a mesh, pose, then exit pose mode | the mesh stays hidden; the camera is unchanged |
| Open two model windows and pose one | the other window keeps its own pose and camera |
| Close a window while posed | the render thread stops and the GPU buffers are released with it |

### Skeleton-free and unrelated resources

`levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0xC85CCB1C0FC2F172.zdr`
(row chain `levels.rpf!5!252`, `prop_am_trophy_fish_06a_batchlod.#dr`, type 2) has
no skeleton and shows no POSE section. Its default render is unchanged: 171
vertices, 158 triangles, one mesh, one material, five reconstructed texture
bindings, complete geometry and textures.

The drawable dictionaries `data.rpf!0x3C114BBB8762BF75.rpf!0x431780D43EF7212A.zdd`,
`data.rpf!0xD21145C64ADDC0C8.rpf!0xC6B6835BA02FDFAD.zdd`,
`data.rpf!0xD21145C64ADDC0C8.rpf!0xF073FD9111A4FB6E.zdd` and
`core_restofworld.rpf!0xD21145C64ADDC0C8.rpf!0xA88ED48FAFB24C23.zdd`, and the
texture dictionary `data.rpf!0x06D66D6DB5BFA8C1.rpf!0x017D774086E5C6BE.ztd` with
five records, are unchanged checks from the earlier acceptance runs.

## A dictionary member with a skeleton

`packs.rpf!0x436BC7C5DE075758.rpf!0x03DFE5C59D87AD52.zdd` (row chain
`packs.rpf!9!5`) is a drawable dictionary declared type 4 (`zdd`) with one member.
Member 0 is `neckwearbowtie_mr1_000_regular_t_un_high_full.#dr` with 69 bones,
69 roots, depth 1, `complete` associations and an `unverified` vertex space.

A dictionary member carries its own skeleton: selecting another member replaces
the bone list, the filter text, the collapse state and the selection, and a
member without a skeleton shows no Skeleton section. No dictionary among the 400
pack dictionaries read holds both a skeleton-bearing and a skeleton-free member,
so the skeleton-free side of that transition is checked by opening one of the
drawable dictionaries above (for example `data.rpf!7!0`) and confirming it has
no Skeleton section at all.

The maintainer accepted this behaviour by hand on revision `1e7100c`.

## A drawable that is not a fragment

`levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0xC85CCB1C0FC2F172.zdr`
(row chain `levels.rpf!5!252`) is declared type 2 (`zdr`) and opens in the **model
viewer** as a plain drawable: `prop_am_trophy_fish_06a_batchlod.#dr`, resource
`0x000043A010`, native split `0xb10`.

| Quantity  |                        Expected |
| --------- | ------------------------------: |
| Vertices  |                             171 |
| Triangles |                             158 |
| Meshes    |                               1 |
| Materials |                               1 |
| Bindings  | 5 (5 resolved, 5 reconstructed) |
| Geometry  |                        Complete |
| Textures  |                        Complete |

## A texture dictionary

`data.rpf!0x06D66D6DB5BFA8C1.rpf!0x017D774086E5C6BE.ztd` (row chain `data.rpf!1!0`)
is declared type 5 (`ztd`) and opens in the **texture dictionary viewer**: 5 hashes
of capacity 5, 5 records, allocation partition agrees.

## Metadata containers are unchanged

Two resources exercise the metadata viewer that the same build carries, which is
the check that the model work did not take over another format's rows. Both are
declared type 11 and neither starts with a drawable's magic, so the viewer choice
is decided by the payload, not by the type.

| Resource | Canonical path | Row chain | Expected |
| -------- | -------------- | --------- | -------- |
| PSIN container | `data.rpf!0x006DD6C9.zmt` | `data.rpf!41` | the **Metadata Viewer** opens; the title bar reads the canonical path; the status line ends `<count> hashes named`, and the tree starts at the schema |
| RBF0 document | `data.rpf!data/ui/loose/helpDataset_core.zmt` | `data.rpf!100` | the **Metadata Viewer** opens; the title bar reads the canonical path; the status line ends `15 names in the document` |
| A drawable row, for contrast | `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft` | `levels.rpf!5!8` | the **model viewer** opens, not the metadata or text viewer |

The drawable row in the third line is the peacock, so the two checks share one
walk through the explorer: if the peacock still opens as a model, the model
route is intact; if the two `.zmt` rows open as metadata, that route is intact
too.

The four metadata forms and the viewer's interactions are covered in
[metadata-viewer-acceptance.md](metadata-viewer-acceptance.md).

## Correction to the previous handoff

The earlier selector list gave `levels.rpf!5!0` for the four-member dictionary.
That row is the tarot-deck fragment (`prop_am_card_tarot_deck_01a.#ft`). The
four-member dictionary is `data.rpf!0x3C114BBB8762BF75.rpf!0x431780D43EF7212A.zdd`
(row chain `data.rpf!7!0`), as listed above. Every other resource in this page
was re-resolved from the installation census and re-read in place.

The skeleton list once called `packs.rpf!26!255` a dictionary member. That row
is declared type 3 (`zft`), a fragment; the 596-bone member drawable is
`ambient_femalebody.#ft`, not a dictionary member.
`packs.rpf!0x436BC7C5DE075758.rpf!0x03DFE5C59D87AD52.zdd` (row chain
`packs.rpf!9!5`) is the dictionary, and it has one member rather than a member
list to switch through.

## Animation Viewer and native playback

The features in this section are described in
[animation-viewer.md](animation-viewer.md). Every number below was printed by an
automated check on these resources, so a different number in the window is a
finding.

### The reference dictionary

Open `anim.rpf!159!100`. A separate window opens with the clip browser on the
left and `TARGET`, `SOURCE`, `BINDING`, `PLAYBACK` and `TRACKS` on the right.

| Item | Expected |
| ---- | -------- |
| Header name | `gameplay@vehicles@car@align@suv@default@rear_left@normal@narrow_door` |
| Header counts | 2 clip(s), 3 animation(s) |
| Structure | `structurally complete`, `native page layout`, no decoder issue |
| Clip list | `pack:/walk_right_rf_90.clip` with `1.833 s`, `Path`, 3 bindings, 3 sampleable |

The clip list must populate before any binding is selected. Selecting a clip
decodes nothing.

### Binding selection is explicit

Select `pack:/walk_right_rf_90.clip`. The `BINDINGS` list shows three rows, none
of them selected, because a clip with several bindings does not pick one:

| Binding | Stored interval | Rate | Clip duration | Source record |
| ------- | --------------- | ---- | ------------- | ------------- |
| 0 | 2.866667 to 4.700000 s | 1.000000 | 1.833333 s | `0xDFC80BC1` at `+0xA0C0`, 142 samples over 4.7 s |
| 1 | 2.933333 to 4.800000 s | 1.018182 | 1.833333 s | `0x0D936757` at `+0xA130`, 73 samples over 4.8 s |
| 2 | 3.000000 to 4.900000 s | 1.036364 | 1.833333 s | `0x3848BCC5` at `+0xA1A0`, 50 samples over 4.9 s |

The second line of each row names the source record as `key 0x<key> at +0x<offset>`,
so two bindings that share a key are still distinguishable.

Find a clip with exactly one sampleable binding in the same dictionary. It
selects itself and the sidebar says `one sampleable binding, selected
automatically`.

### Source time against clip time

Select binding 0. `SOURCE . BINDING 0` reports:

```text
4.700000 s at rate 1.000000 . 4.700000 s of clip time
142 sample(s) . 0.033333 s apart . 30.000 Hz . 143 track(s) . 1 block(s)
timing consistent . blocks [142]
```

The slice line under the binding list reports
`source samples 86..=141` and `clip 1.833333 s`. Rate 1.0 makes source seconds
and clip seconds numerically equal here; binding 1 and 2 do not, which is why
both columns exist.

### Track inspector

`TRACKS . 143` lists every track. Its header says `143 shown` with an empty
filter.

| Check | Expected |
| ----- | -------- |
| Track rows | Index, channel name, channel key, target key, value shape |
| Filter `bone rotation` | Only bone rotation rows |
| Filter a bone name after attaching | The rows that drive that bone |
| Selection | The footer reads `track <n> . stored source sample <i> at <t> s: <value>` |
| Unknown channels | 48 rows carry a channel key that is not rotation or translation |

### Attaching a target

Leave the target empty first. The centre of the window says `Attach a model or
skeleton to play this clip.` and the `BINDING` section stays empty. Clips,
bindings, source timing and tracks remain readable.

Type `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` and press
`Attach`. The attached line reads `ambient_femalebody.#ft . 596 bone(s) . 16
root(s)`. The viewport shows the skeleton and no mesh.

The bar above the viewport offers `Skeleton`, `Geometry` and `Geometry +
Skeleton`. `Skeleton` is selected. The reference model is a 25-vertex proxy, so
the geometry buttons work but show a quad rather than a body. Pressing
`Geometry` hides the overlay and shows the proxy; `Geometry + Skeleton` shows
both. Switching modes must not move the playhead, change the sample number or
change the pose shown.

`BINDING` reports a partial result, which is expected on this pair:

```text
partial binding . 92 of 95 recognised skeletal track(s) resolved . 3 unresolved .
2 distinct unresolved target(s) . 0 ambiguous
143 track(s): 64 rotation, 31 translation, 48 unknown channel . 65 driven bone(s) .
0 duplicate mapping(s)
```

`Detach` removes the skeleton and restores the authored rendering.

### Playback controls and the clock

With binding 0 selected and the model attached, the status line under the
buttons reads:

```text
0.000 / 1.833 s . source 2.867 s . sample 86 . ready . stored . 1.00x
```

| Action | Expected |
| ------ | -------- |
| `Play` | The skeleton moves and the numbers advance; the state reads `playing` |
| `Pause` | The numbers stop and stay where they were |
| `Stop` | Back to `0.000 / 1.833 s . source 2.867 s . sample 86 . ready` |
| End glyph | `1.833 / 1.833 s . source 4.700 s . sample 141` |
| Start glyph | Back to sample 86 |
| Right glyph from the start | Sample 87, one stored sample forward |
| Left glyph at the start | Stays on sample 86 and shows no error |
| `1x`, `2x`, `0.5x` | Speed changes and the playhead does not jump |
| `Loop` off, play to the end | State becomes `ended` and the final pose stays |
| `Loop` on, play past the end | The playhead wraps to near 0 and keeps playing |

The clock derives its position from monotonic time. A window that is slow to
redraw must still reach the same playhead for the same elapsed time, so comparing
a 1x run with a 2x run over ten seconds is a fair check: the 2x run reaches the
end and the 1x run gets halfway.

### Stored and smooth

With `Stored` selected, stepping and scrubbing land on the stored samples the
`SOURCE` line counts. With `Smooth` selected the pose between two samples is
interpolated and the status line says `smooth`. The two differ visibly at a
frame boundary: select sample 86, then switch the rule, and the pose changes
only where the interpolation is active.

`Smooth` is a caller policy, not a native statement, and the panel says so.

### Timeline

Click the timeline at 25, 50 and 75 percent. The playhead and the sample number
follow. Drag while playing: playback suspends during the drag and resumes from
the released position. Drag while paused: it stays paused on release.

With the 56 stored samples that binding 0 spans, the bar shows one tick per
sample. A slice that spans more than 120 samples shows no ticks.

### A second dictionary and the same key twice

Open `anim.rpf!159!180` and select the binding whose source record is `0xDFC80BC1`
at `+0x6BBB0`. `SOURCE` reports `1,023 sample(s)`, `147 track(s)`, two blocks
`[512] [512]` and `timing consistent`. Scrubbing across the block join shows the
pose that repeats there, which is the frame the decoder dropped.

Open `anim.rpf!159!140` and select the binding whose source record is
`0x0D936757`. `SOURCE` reports `522 sample(s)`, `6 track(s)` and blocks
`[272] [251]`. The same dictionary also holds `0x71512ED9` as a 38-frame record,
while `anim.rpf!159!180` holds that key as a 469-frame record at `+0x6B9F0`. Both
load, and neither replaces the other: the window identifies a source by resource
and record offset, never by key alone.

### A skeleton that shares no bone with the clip

Attach `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft`
instead. The attached line reads `mint_peacock_taxidermy_01.#ft . 10 bone(s) . 4
primitive(s)`.

`BINDING` reports `no supported skeletal track resolves on this target` in the
error colour, the count of resolved tracks is 0, and playback leaves the pose at
the reference pose. Nothing is forced onto bone 0 and nothing is guessed from a
name.

### A motion dictionary is not playable

Open `anim.rpf!2!0`. The window lists 2 clip(s), both with form `Motion`, 0
animation(s), and no binding can be selected. The binding list says `This clip
names no animation this build decodes.` instead of guessing at data the decoder
does not locate.

### The Model Viewer workflow

Open `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` in the Model
Viewer and press `Animate`. The side panel gains an `ANIMATION` section with the
same clip browser and the same playback panel, applied to the geometry already
loaded.

| Action | Expected |
| ------ | -------- |
| Select binding 0 | The 25-vertex proxy moves with the clip; no second decode of the model |
| `Exit Animation` | The pose disappears and the authored rendering returns |
| `Stop` | The playhead returns to the first sample; the pose stays |
| Pose a bone while animated | The pose controls refuse with `An animation owns the pose. Exit Animation before posing manually.` |
| `Hide Animation` | The section closes and the pose is removed |
| Partial binding | The sentence `partial binding · 92 of 95 recognised skeletal track(s) resolved` shows under the section |
| A model with no skeleton | The section says `This model carries no skeleton, so no native animation can pose it.` |

### Lifecycle

- Pause the playback and leave the window alone. The window does not resample
  and does not request frames; the status numbers stay put.
- Select a second clip while a slow binding decode is still running. The newer
  selection wins and the playhead resets to the new clip start.
- Close the Animation Viewer while a dictionary is loading. It closes at once
  and no error appears.
- Open and close the viewer ten times. No stale pose is applied to a later
  target, and the process stays responsive.

## Animation acceptance walkthrough

This is the ordered script. Each step names the resource by canonical path and
the exact result to look for. The row selectors in the table above are the
technical fallback; nothing here needs them or a extracted file.

### Build

| Item | Value |
| ---- | ----- |
| Accepted revision | `516a84d`, code `00c745c` |
| Executable | `E:\source\leonidaforge\leonida-forge\target\release\leonida-forge.exe` |
| Accepted build SHA-256 | `F9D37C0DAD685DC8A4513DC1EF8D739CE91D1BE879EF058EA3A23E88C38BD853` |
| Accepted build size | 28,526,592 bytes |
| Build | `cargo build --release -p lforge-desktop` from the main checkout |
| Game root | `D:\GTA VI`, read only |

The maintainer accepted the build made from `00c745c`. Every commit after that
revision adds tests or documentation only, so the integrated checkout builds the
same behaviour. The hash identifies that particular build: rebuilding the same
source produces the same behaviour, and the build was not checked for byte
reproducibility because the linker embeds its own metadata.

### The standalone viewer

1. **Open the primary dictionary.** `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0x559D556C608E3C24.zcd`.
   A separate window opens. Header: `gameplay@vehicles@car@align@suv@default@rear_left@normal@narrow_door`,
   2 clip(s), 3 animation(s), `structurally complete`, `native page layout`.
2. **Inspect without a model.** Select `pack:/walk_right_rf_90.clip`. `SOURCE . BINDING` lines
   appear only after a binding is chosen; before that the centre says `Attach a model or
   skeleton to play this clip.` and `TRACKS` stays empty.
3. **Explicit selection among three bindings.** The `BINDINGS` list shows the three rows of
   the table above, none selected. There is no automatic choice.
4. **Attach the compatible model.** Type
   `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` in `TARGET`, press `Attach`.
   The attached line reads `ambient_femalebody.#ft · 596 bone(s) · 16 root(s)`.
5. **Partial binding.** `BINDING` reads
   `partial binding · 92 of 95 recognised skeletal track(s) resolved · 3 unresolved · 2 distinct unresolved target(s) · 0 ambiguous`
   with `143 track(s): 64 rotation, 31 translation, 48 unknown channel · 65 driven bone(s) · 0 duplicate mapping(s)`.
6. **Select binding 0.** The status line reads
   `0.000 / 1.833 s · source 2.867 s · sample 86 · ready · stored · 1.00x`.
7. **Play in skeleton-only mode.** `Skeleton` is selected; `Play` moves the bones and the
   numbers advance. The status bar's `frame(s) submitted` counter rises.
8. **Switch to geometry.** `Geometry` hides the overlay and shows the 25-vertex proxy. The
   sample number and the playhead do not move.
9. **Switch to geometry with the overlay.** `Geometry + Skeleton` shows both. `Reset View`
   frames the geometry and the bones together.
10. **Pause and resume.** `Pause` holds the numbers; `Play` continues from the same position.
11. **Stop.** `Stop` returns to `0.000 / 1.833 s · source 2.867 s · sample 86` and the pose
    returns to the clip's first sample.
12. **Seek to 0.9 s.** Click the timeline at 49 percent of 1.833 s. The readout shows
    `source 3.767 s · sample 113`, and the same value appears in the slider's clip time.
13. **Seek to the endpoint.** The end glyph shows `1.833 / 1.833 s · source 4.700 s · sample 141`.
    `Play` from here restarts at 0.000.
14. **Step.** From the first sample the right glyph reaches sample 87; the left glyph at the
    start stays on 86 and reports no error. Stepping over 80 presses stays inside 86..=141.
15. **Loop.** With `Loop` off, playing to the end shows `ended` and keeps the final pose.
    With `Loop` on the playhead wraps to near zero and keeps playing.
16. **Speed.** `0.5x`, `1x`, `2x` change the rate and never jump the playhead. Half the time
    at 2x covers the same distance as the full time at 1x.
17. **Stored against smooth.** The `Sample` row switches rules. Under `Smooth` the status
    line says `smooth` and the track footer ends with `smooth rule: generic interpolation
    between stored samples, not native playback`. Under `Stored` it ends with
    `stored rule: nearest stored sample`.
18. **Binding 1.** Select binding 1. The source line shows `0x0D936757 at +0xA130`,
    `73 sample(s) over 4.800000 s`, slice `44..=72`, and `6 of 6` recognised tracks
    resolved.
19. **Binding 2.** Select binding 2. The source line shows `0x3848BCC5 at +0xA1A0`,
    `50 sample(s) over 4.900000 s`, slice `30..=49`, `38 of 38` resolved. Switching bindings
    stops the previous playback and resets the playhead.
20. **Current-pose Reset View.** With the overlay on and a sampled pose showing, `Reset View`
    frames the animated bones, not the authored ones. Hiding every mesh and resetting frames
    the bones alone.
21. **Exit Animation.** `Detach` removes the target and the authored rendering returns; the
    header still lists the dictionary and the clip list still works.
22. **Model first.** Open
    `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` in the Model Viewer, press
    `Animate`, then type the dictionary path in the picker and choose binding 0.
23. **Shared playback.** The controls, the timeline, the numbers and the binding sentence are
    the same as in the standalone viewer, applied to the geometry the Model Viewer already
    decoded.
24. **Pose ownership.** Press the pose controls while a clip is selected. They refuse with
    `An animation owns the pose. Exit Animation before posing manually.` `Exit Animation`
    restores the authored model and the pose controls work again.

### The dictionary viewer

25. **Open an ordinary dictionary.** `packs.rpf!0x436BC7C5DE075758.rpf!0x03DFE5C59D87AD52.zdd`.
    Members list and the first member loads.
26. **Available animation workflow.** Press `Animate`. The `ANIMATION` section appears with
    the picker and the panel. Type
    `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0x559D556C608E3C24.zcd` and choose a
    binding.
27. **State isolation.** Select another member. The pose disappears, the section's binding
    sentence clears, and the new member is shown authored. Re-selecting the animation's clip
    binds it to the new member's skeleton (69 bones for the bowtie member), not the old one.
28. **Incompatible model.** In the standalone viewer attach
    `levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x0781E13426B493CF.zft`
    (`mint_peacock_taxidermy_01.#ft`, 10 bones) and choose binding 0.
29. **No mapping, no deformation.** `BINDING` reads
    `no supported skeletal track resolves on this target`, the pose stays at the reference
    pose, and the geometry does not move. This is a reporting result, not a crash.
30. **A motion dictionary.** `anim.rpf!anim/motions/gameplay/traversal/generic/jump.rpf!0xE4CFCAA3A1A454D6.zpm`.
31. **Structural inspection, disabled playback.** 2 clip(s) with form `Motion`, 0 animation(s),
    and the binding list says `This clip names no animation this build decodes.`
32. **The 1,023-sample source.** `anim.rpf!anim/ingame/gameplay/vehicles/clip_car.rpf!0xBC48F896691FA193.zcd`,
    the binding whose record is `0xDFC80BC1` at `+0x6BBB0`. `SOURCE` reports
    `1,023 sample(s)`, `147 track(s)`, blocks `[512] [512]`, `timing consistent`.
33. **Independent windows.** Open the standalone viewer twice. Changing a binding in one does
    not move the other's playhead, and both keep their own counters.
34. **Rapid interaction.** Scrub while dragging the pointer, and click through several
    bindings quickly. The playhead follows the latest request, the picker's decode count
    stays bounded (`one running, one waiting` at most), and no stale pose is shown.
35. **Camera and visibility.** Orbit and zoom, change the display mode, then switch bindings.
    The camera and the per-mesh visibility choices survive.
36. **Close during pending work.** Start a member load and close the window immediately. It
    closes at once, no error is shown, and the process stays responsive.
37. **The other viewers.** A static drawable
    (`levels.rpf!levels/americas/props/furniture/am_ornaments.rpf!0x00F3FFFF0AB33AD1.zft`), a
    drawable dictionary
    (`data.rpf!0x3C114BBB8762BF75.rpf!0x431780D43EF7212A.zdd`), the texture dictionary
    (`data.rpf!0x06D66D6DB5BFA8C1.rpf!0x017D774086E5C6BE.ztd`) and a metadata document open
    and behave as before.

### Known limits of this script

- No real dictionary member in the verified corpus carries a skeleton that a
  verified animation binds. Member-local animation is therefore checked
  synthetically (`MemberAnimation`, the panel core and the shared picker tests)
  and on the bowtie dictionary for enumeration, member switching and the
  unsupported weight rejection. Step 26-27 exercises attachment and isolation; a
  pose-delta assertion on a real member is not available.
- The proxy model is a 25-vertex quad, so the geometry modes show movement
  rather than a body.

## Where the paths come from

Every canonical path on this page was produced by the explorer's own path model:
the harness `reports_canonical_resource_paths` in
`apps/desktop/src/files/canonical_paths.rs` resolves each row chain through
`files::list_with`, which is the function the explorer uses, and prints the
`Resource path`, the `Resource identity`, the declared type and the decoded
member name. Nothing here was typed by hand. The harness only reports; the
comparison with the window is the reader's.

Run it with:

```text
cargo test -p lforge-desktop --bin leonida-forge -- --ignored --nocapture reports_canonical_resource_paths
```

with `LF_PATH_CASES` naming a list of row chains, `LF_TEST_GAME_ROOT` the game
root and `LF_TEST_EXECUTABLE` the game executable.
