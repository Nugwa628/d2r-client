# Performance log (`perf-log.txt`)

Turn on **Performance Log** in the gameplay options (`gameplay.perf_log`). The file is written to the settings folder
and rotates to `perf-log.prev.txt` at 10 MiB. With the option off nothing is written and no frame detail is collected.

## Lines

| Line | When | Content |
|---|---|---|
| `PERF` | every 2 s (`D2R_PERF_LOG_INTERVAL_MS`, 500 to 10000) | interval averages; `ms=mean/p95/p99/max` |
| `WORST` | after each `PERF` | the slowest frame of that interval, same fields as `SPIKE` |
| `SPIKE` | a frame over 50 ms, at most 5 a second | that frame |
| `PHASES`, `DETAIL` | after a `WORST` or `SPIKE` line of a world frame | where that frame's time went |

All times are milliseconds. `of=` names the line a `PHASES` / `DETAIL` pair belongs to (`worst` or `spike`), and
`act=` / `area=` are the act and level id (`Levels.txt` `Id`) of the frame.

## `PHASES`

Frame-thread time of the renderer, in order: `demand poll facts_gen residency pump bind evict env stage
enc_terrain_std enc_grass_refl enc_foliage enc_particles sub_collect submit complete`.

- `env`: environment, lights and fires.
- `stage`: per-frame CPU data of everything drawn.
- `sub_collect`: waiting for the threads that finish command buffers.
- `complete`: waiting for the GPU to finish earlier frames. A large value means the frame is GPU bound.

## `DETAIL`

| Field | Meaning |
|---|---|
| `stage_terrain`, `stage_models`, `stage_hero`, `stage_camp`, `stage_monsters` | parts of `stage` |
| `units` | monsters staged, live and corpses |
| `mon_pose`, `mon_bank`, `mon_cold`, `mon_fur` | monster pose and skinning, frame data, cold tint, fur |
| `enc_models`, `enc_shadow`, `enc_units` | command recording of scenery models, shadows, units |
| `ptc_select`, `ptc_update`, `ptc_encode` | particle simulation and selection (may run beside other phases), upload, recording |
| `gpu_shadow`, `gpu_standard`, `gpu_particles`, `gpu_ao` | GPU time of those passes; `-` without GPU timestamps. They come from the newest finished GPU frame, a few frames behind |
| `spots` | spotlights of the frame |
| `tile_lights_max` | most point lights in one screen tile; `-` when lights are not tiled |

## Recording a slow area

1. Turn the option on before travelling there.
2. Play through the area, then stand still for a few seconds where it is slow.
3. Turn the option off or quit, and send `perf-log.txt` (and `perf-log.prev.txt` if present).
