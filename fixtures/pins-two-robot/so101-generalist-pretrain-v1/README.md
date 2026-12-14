---
license: apache-2.0
tags:
  - robotics
  - so101
  - lerobot
  - manipulation
  - pretraining
task_categories:
  - robotics
pretty_name: SO-101 Generalist Pretraining Corpus
---

# SO-101 Generalist Pretraining Corpus

A cleaned, bug-fixed, training-ready aggregation of **13,969 teleoperated episodes
across 406 distinct tasks**, built for pretraining generalist manipulation policies
(SmolVLA, pi0-family, or similar) on the SO-101 robot arm. This is the **seen** half
of a two-dataset pair designed to measure real task-level generalization, not just
in-distribution fit — see [`arash2060/so101-heldout-tasks-v1`](https://huggingface.co/datasets/arash2060/so101-heldout-tasks-v1)
for the companion **held-out** dataset.

## Where the data comes from

This dataset is built on top of [`dongyoonkim/so101-pi05-base-dataset`](https://huggingface.co/datasets/dongyoonkim/so101-pi05-base-dataset),
itself a rigorously assembled aggregation of **156 source datasets** pulled from the
Hugging Face Hub, via a documented pipeline (github.com/jinnymo/so101-pi05-base):
11,270 Hub repos crawled → 1,724 SO-101/SO-100 datasets confirmed → filtered for
episode count, non-simulated data, and matching action-space convention →
fingerprint-deduplicated by `(episode length, mean action)` → 156 final sources, each
with a declared license (149 Apache-2.0, 1 MIT, 6 Apache-2.0 from the aggregator's
own recordings). The upstream aggregator's own `ATTRIBUTION.md`, `LICENSE`, and
`README.md` are bundled unmodified in this repo under `attribution/` — they satisfy
Apache-2.0 §4 for every one of the 156 sources and are the authoritative provenance
record. We are a further derivative of that aggregation (format conversion plus the
data-quality fixes detailed below); we make no separate ownership claim over the
underlying recordings.

**406 unique task descriptions** span pick-place across many object/color
combinations, stacking, sorting, chess moves, tool handling, and plush-toy
manipulation — genuine task diversity, not 156 near-duplicates of the same motion.

## What's included

| | |
|---|---|
| Episodes | 13,969 |
| Frames | 7,272,752 |
| Unique tasks | 406 |
| Source datasets | 156 |
| FPS | 30 |
| Format | LeRobotDataset v3.0 |
| Cameras | 3 (`camera1`/base, `camera2`/left-wrist, `camera3`/right-wrist) |
| Action/state space | 6-DoF joint positions (`shoulder_pan`, `shoulder_lift`, `elbow_flex`, `wrist_flex`, `wrist_roll`, `gripper`) |

## The splits ("cuts")

This dataset ships with the **exact train/val/test split used in our own pretraining
run**, at `splits/megadataset_split_manifest.json` — a JSON file of three episode-index
lists:

```json
{"train": [...11453 episode indices...], "val": [...1033...], "test": [...1033...]}
```

| Split | Episodes | Purpose |
|---|---|---|
| `train` | 11,453 | Pretraining |
| `val` | 1,033 | In-distribution validation during pretraining |
| `test` | 1,033 | Held-out, in-distribution final eval |

The split is **stratified per-task** (not a blind random cut) so that every task
present in the corpus is represented in all three partitions, and it's **frozen** —
regenerating it from scratch would require re-deriving per-source episode ranges
from `meta/sources.json`, so we're publishing it as-computed rather than making
users reconstruct it themselves.

450 episodes from 5 sources with real metadata defects (10fps data mislabeled as
30fps, which breaks LeRobot's timestamp-tolerance check if loaded at face value)
are **excluded from the splits entirely**, matching the original aggregator's own
training recipe.

To load just the train split:

```python
import json
from lerobot.datasets.lerobot_dataset import LeRobotDataset

manifest = json.load(open("splits/megadataset_split_manifest.json"))
dataset = LeRobotDataset("arash2060/so101-generalist-pretrain-v1", episodes=manifest["train"])
```

## Why a companion held-out dataset exists

Training and evaluating on splits of the *same* 156-source pool only tells you
whether a policy fits this particular data distribution — it says nothing about
whether pretraining on it actually helps on **tasks it has never seen**. We built
[`so101-heldout-tasks-v1`](https://huggingface.co/datasets/arash2060/so101-heldout-tasks-v1)
specifically to answer that: 6 additional source datasets, confirmed to have **zero
overlap** with this corpus's 156 sources, reserved entirely for generalization
testing. A policy pretrained here should never see a single frame of that dataset
until zero-shot/fine-tune evaluation.

## Data cleanup performed to make this trainable

The raw 156-source aggregation had six distinct, real data-quality defects that
would otherwise crash training or silently corrupt gradients. All are fixed in the
data shipped here:

1. **Format conversion.** Source was LeRobot v2.1; converted to v3.0 via
   `lerobot.datasets.v30.convert_dataset_v21_to_v30`.
2. **Mislabeled framerate.** 450 episodes across 5 sources were recorded at 10fps
   but declared as 30fps in their original metadata. Excluded by source rather than
   loosened via a wider timestamp tolerance (which would silently mispair frames
   instead of catching the problem).
3. **Mixed dtypes.** 971 of 13,969 episodes stored `action`/`observation.state` as
   `float64` instead of `float32` (an artifact of merging 156 sources with
   inconsistent original dtypes) — coerced to a single consistent `float32` across
   every episode.
4. **Non-monotonic video timestamps.** Some source videos had out-of-order decode
   timestamps (DTS), which breaks LeRobot's video re-chunking step outright. Fixed by
   clamping any out-of-order packet's timestamp forward to the previous packet + 1,
   the standard remedy for this class of concatenation discontinuity.
5. **Missing/incomplete per-episode statistics.** 11,133 episodes were missing
   quantile keys (`q01/q10/q50/q90/q99`) in their stats, and 150 episodes were
   missing stats blocks entirely for `action`/`observation.state`. Quantile gaps
   were filled from each episode's own mean (unused by standard training
   normalization); the 150 fully-missing blocks were recomputed for real from each
   episode's own underlying data — never approximated.
6. **Genuine video corruption and resolution inconsistency**, found and fixed
   *downstream* in the training library itself (not in this data release, but
   directly relevant to using it safely): a small number of physical video files
   have corrupted AV1/HEVC bitstream segments, and a handful of per-source cameras
   are at a different actual resolution than their declared shape. If you train with
   a lerobot version that doesn't yet handle this gracefully, you may see
   `IndexError`/`RuntimeError: stack expects each tensor to be equal size` crashes
   partway through an epoch. We patched LeRobot's dataset reader to substitute a
   masked zero-frame for genuinely corrupt decodes (`{camera}_padding_mask=False`,
   consumed correctly by SmolVLA's own attention-masking path) and to resize
   (not discard) frames that decode fine but at the wrong resolution — contributed
   upstream to [huggingface/lerobot](https://github.com/huggingface/lerobot). If
   you hit these errors on an older lerobot version, update first.

## Normalization

No pixel-level normalization is baked into the stored data — frames are stored as
standard 8-bit video, decoded to `[0,1]` float32 (or raw `uint8` if you pass
`return_uint8=True`) by LeRobot's own loader, exactly like any other LeRobotDataset.
Action/state normalization statistics (mean/std/min/max/quantiles) are computed
per-episode and aggregated dataset-wide in `meta/stats.json`, following the standard
LeRobot convention — any `lerobot-train` run will pick these up automatically for
whichever normalization mode the policy config specifies (SmolVLA defaults to
mean/std for action and state, identity/fixed-ImageNet-stats for images).

## License

Apache 2.0, inherited from the 156 upstream source datasets (149 Apache-2.0 + 1 MIT +
6 Apache-2.0 from the original aggregator's own recordings). Full attribution,
license text, and the upstream aggregator's own dataset card are bundled unmodified
at `attribution/ATTRIBUTION.md`, `attribution/LICENSE`, and `attribution/README.md`.

## Data quality audit (added 2026-11-07)

An audit of this corpus found issues that matter for training. Nothing was deleted from the published files;
instead, ready-made episode lists are provided (original episode indices, usable as `--dataset.episodes`).

- **304 episodes (2.2%) are simulation, not teleoperation**, despite "non-simulated data" being listed as a filter above
  (sources `CoRL2026-CSI/IsaacLab-SO101-PullCube-100epi-10fps-appendix`, `EverNorif/so101_place_orange_isaaclab`,
  `aaronsu11/so101_fruit_leisaac`, `omkarmayekar555/sim_so101_follower_14_OCT_1_6_loc_one_orange`). Confirmed by manual labeling of
  [`so101-generalist-pretrain-v1-source-samples`](https://huggingface.co/datasets/arash2060/so101-generalist-pretrain-v1-source-samples).
- **603 episodes have no decodable base-camera video** (malformed AV1 bitstreams in the merged video files; libdav1d and ffmpeg both reject them).
- **90 episodes have an all-black base camera** (all of source `self/skill_eraser_move_v2`; state/action data are fine).
- **1 exact duplicate episode** (identical action+state) inside one IsaacLab source. No duplicates across sources or against the held-out set
  (checked by exact and rounded action/state hashes, identical frames, and perceptual hashes), consistent with the upstream fingerprint dedup.
- Sources have native data rates of 10/20/30 Hz inside a dataset declared at `fps=30`: look frames up by timestamp, don't assume 30 Hz.

Episode lists (original indices):
- `splits/with_sim_{train,val,test}.json`: the split from `splits/megadataset_split_manifest.json`, minus undecodable, black-camera and duplicate episodes.
- `splits/without_sim_{train,val,test}.json`: the same, also minus the simulation episodes.
- `quality/exclusion_sets.json` (each exclusion set) and `quality/duplicate_groups*.json` (duplicate sweep reports).
