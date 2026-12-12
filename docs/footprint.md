# Footprint measurements

TM memory = private working set (what Task Manager shows). Private bytes = committed memory incl. graphics driver. CPU = average over the run, as % of all logical CPUs.

| Label | Date | Seconds | Avg TM memory MB | Max TM memory MB | Avg private bytes MB | Avg CPU % |
|---|---|---|---|---|---|---|
| T3 collapsed idle | 2026-12-06 15:08 | 60 | 24.6 | 24.6 | 48.1 | 0 |
| T4 collapsed idle (after expand) | 2026-12-06 15:19 | 60 | 34.8 | 35.2 | 62.3 | 0.009 |
| T5 idle (poll 100ms, hooks) | 2026-12-06 15:33 | 60 | 29.4 | 29.4 | 53.1 | 0.015 |
| T7 idle, music playing (slim) | 2026-12-06 15:53 | 30 | 37.6 | 38.3 | 63.9 | 0.008 |
| T10 idle (notch shape, restyle) | 2026-12-06 16:23 | 20 | 42.8 | 43.2 | 71.1 | 0 |
| 1.2.6 idle, dock on (second PC) | 2026-12-10 21:42 | 60 | 40.1 | 40.8 | 119.2 | 0.099 |
| 1.2.7+ idle, dock on, before optimising | 2026-12-12 15:36 | 60 | 24.2 | 25.2 | 81.1 | 0.17 |
| 1.2.7+ idle, dock on, after optimising | 2026-12-12 16:46 | 60 | 23.2 | 24.1 | 78.9 | 0.159 |
