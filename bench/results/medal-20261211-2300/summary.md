# medal benchmark, 2026-12-11 23:00

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- app version: 2650.738.1
- audio: allPcAudio, mic on
- bitrate: 50M
- data and cache, MB: 1343
- encoder: GPU, H265, NVIDIA GeForce RTX 5070 Ti
- fps: 60 VFR
- game: bf6
- overlay: off
- program files, MB: 1943
- recorder version: 2650.4361.1
- resolution: QHD
- state: buffering in the background, window not in use, no clip saved during the run

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 10.9 | 11 | 11 | 11 |
| CPU, % of one core | 18.72 | 18.64 | 31.02 | 58.25 |
| CPU, % of all 16 logical | 1.17 | 1.16 | 1.94 | 3.64 |
| Private bytes, MB | 1798.97 | 1814.4 | 1819.1 | 1830.5 |
| Private working set, MB | 723.49 | 724.8 | 749.4 | 759.6 |
| Working set (shared pages counted per process), MB | 1444.01 | 1444.8 | 1474.3 | 1498.2 |
| Threads | 291.18 | 291 | 293 | 294 |
| Handles | 7199.71 | 7199 | 7241 | 7255 |
| Disk read, KB/s | 6.19 | 0.7 | 2 | 1501.7 |
| Disk write, KB/s | 3.19 | 0.7 | 2.5 | 110.5 |
| GPU 3D, % (summed over engines) | 1.38 | 1.38 | 1.43 | 1.6 |
| GPU video encode, % (summed over engines) | 20.25 | 20.24 | 20.62 | 21.96 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 644.16 | 652.7 | 652.8 | 652.8 |
| GPU shared memory, MB | 64.48 | 59.6 | 72.4 | 72.4 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 4.9 | 5 | 5 | 5 |
| CPU, % of one core | 17.91 | 17.4 | 30 | 58.25 |
| CPU, % of all 16 logical | 1.12 | 1.09 | 1.88 | 3.64 |
| Private bytes, MB | 965.96 | 970.8 | 972.5 | 973.1 |
| Private working set, MB | 300.12 | 304.6 | 306.8 | 307.5 |
| Working set (shared pages counted per process), MB | 480.65 | 485.7 | 487.9 | 488.6 |
| Threads | 123.01 | 123 | 124 | 124 |
| Handles | 2767.91 | 2776 | 2783 | 2783 |
| Disk read, KB/s | 0.05 | 0 | 0.3 | 2 |
| Disk write, KB/s | 0 | 0 | 0 | 0.1 |
| GPU 3D, % (summed over engines) | 1.38 | 1.38 | 1.43 | 1.51 |
| GPU video encode, % (summed over engines) | 20.25 | 20.24 | 20.62 | 21.96 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 499.8 | 500.2 | 500.2 | 500.2 |
| GPU shared memory, MB | 45.45 | 45.5 | 45.5 | 45.5 |

## UI

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 6 | 6 | 6 | 6 |
| CPU, % of one core | 0.81 | 0 | 3.16 | 49.13 |
| CPU, % of all 16 logical | 0.05 | 0 | 0.2 | 3.07 |
| Private bytes, MB | 833.01 | 843.3 | 846.2 | 857.9 |
| Private working set, MB | 423.38 | 434.1 | 442.2 | 452.9 |
| Working set (shared pages counted per process), MB | 963.35 | 973 | 985.9 | 1012.8 |
| Threads | 168.17 | 168 | 170 | 172 |
| Handles | 4431.8 | 4438 | 4481 | 4491 |
| Disk read, KB/s | 6.14 | 0.7 | 1.7 | 1500.8 |
| Disk write, KB/s | 3.18 | 0.7 | 2.5 | 110.5 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0.21 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 144.31 | 152.5 | 152.6 | 152.6 |
| GPU shared memory, MB | 19.02 | 14.1 | 26.9 | 26.9 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| bf6 CPU, % of all 16 logical | 50.33 | 46.28 | 68.15 | 74.25 |
| bf6 GPU 3D, % | 73.77 | 73.05 | 91.67 | 93.09 |
| bf6 private bytes, MB | 10146.48 | 9910.1 | 10814.3 | 10829.8 |
| System CPU time, % | 64.4 | 63.93 | 81.78 | 88.28 |
| System CPU utility, % (Task Manager figure, uncapped) | 93.46 | 91.74 | 114.63 | 124.64 |
| System GPU 3D, busiest engine, % | 77.96 | 77 | 95.65 | 99.06 |
| System GPU video encode, busiest engine, % | 10.29 | 10.25 | 10.51 | 12.82 |
| This sampler, % of one core | 6.2 | 3.15 | 19.56 | 98.26 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| MedalEncoder (20096) | main | recorder | 17.78 | 58.25 | 895.3 | 291.2 | 499.8 | 20.25 | 1.38 |
| Medal (4592) | main | ui | 0.35 | 6.24 | 204.8 | 103.8 | 0 | 0 | 0 |
| Medal (18280) | gpu-process | ui | 0.29 | 49.13 | 361.7 | 121.6 | 144.3 | 0 | 0 |
| Medal (18440) | renderer | ui | 0.14 | 4.68 | 216 | 171.8 | 0 | 0 | 0 |
| MedalSteamUtils (2068) | main | recorder | 0.14 | 1.69 | 66.7 | 8.3 | 0 | 0 | 0 |
| Medal (6532) | utility (NetworkService) | ui | 0.03 | 1.58 | 30.9 | 21 | 0 | 0 | 0 |
| Medal (11588) | utility (AudioService) | ui | 0 | 0 | 10.6 | 4.5 | 0 | 0 | 0 |
| crashpad_handler (20784) | main | recorder | 0 | 0 | 1.6 | 0.3 | 0 | 0 | 0 |
| conhost (20132) | main | recorder | 0 | 0 | 1.2 | 0.2 | 0 | 0 | 0 |
| Medal (17688) | crashpad-handler | ui | 0 | 0 | 9.1 | 0.6 | 0 | 0 | 0 |
| conhost (22696) | main | recorder | 0 | 0 | 1.2 | 0.2 | 0 | 0 | 0 |

CPU check: the OS charged 56.4 CPU-seconds over 301 s to the 11 processes alive throughout, 18.75% of one core; the samples average 18.72%.
