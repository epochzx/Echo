# medal benchmark, 2026-12-12 01:28

120 samples over 120 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- app version: 2650.738.1
- audio: allPcAudio, mic on
- bitrate: 50M
- clip length, s: 30
- data and cache, MB: 1375
- encoder: GPU, H265, NVIDIA GeForce RTX 5070 Ti
- fps: 60 VFR
- game: WardogsClient-Win64-Shipping
- overlay: off
- program files, MB: 1943
- recorder version: 2650.4361.1
- resolution: QHD
- state (intended): buffering in the background

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 10.75 | 11 | 11 | 11 |
| CPU, % of one core | 18.72 | 17.3 | 32.53 | 66.38 |
| CPU, % of all 16 logical | 1.17 | 1.08 | 2.03 | 4.15 |
| Private bytes, MB | 1738.71 | 1738.7 | 1741.4 | 1741.6 |
| Private working set, MB | 626.75 | 623.4 | 642.7 | 643 |
| Working set (shared pages counted per process), MB | 996.81 | 995 | 1010.5 | 1010.9 |
| Threads | 291.68 | 292 | 294 | 294 |
| Handles | 7086.68 | 7107 | 7116 | 7119 |
| Disk read, KB/s | 0.23 | 0 | 0.8 | 3.3 |
| Disk write, KB/s | 0.92 | 0 | 0.7 | 95 |
| GPU 3D, % (summed over engines) | 1.63 | 1.64 | 1.69 | 1.7 |
| GPU video encode, % (summed over engines) | 20.2 | 20.25 | 20.62 | 23.46 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 634.1 | 634.1 | 634.1 | 634.1 |
| GPU shared memory, MB | 61.37 | 61.4 | 61.4 | 61.4 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 4.75 | 5 | 5 | 5 |
| CPU, % of one core | 18.26 | 17.08 | 31.09 | 66.38 |
| CPU, % of all 16 logical | 1.14 | 1.07 | 1.94 | 4.15 |
| Private bytes, MB | 995.02 | 995.3 | 997.4 | 997.7 |
| Private working set, MB | 372.2 | 370.7 | 380.2 | 380.6 |
| Working set (shared pages counted per process), MB | 505.83 | 505.4 | 515.4 | 515.8 |
| Threads | 125.11 | 125 | 127 | 127 |
| Handles | 2788.94 | 2811 | 2818 | 2823 |
| Disk read, KB/s | 0.12 | 0 | 0.8 | 3.3 |
| Disk write, KB/s | 0.01 | 0 | 0.1 | 0.3 |
| GPU 3D, % (summed over engines) | 1.63 | 1.64 | 1.69 | 1.7 |
| GPU video encode, % (summed over engines) | 20.2 | 20.25 | 20.62 | 23.46 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 529.6 | 529.6 | 529.6 | 529.6 |
| GPU shared memory, MB | 58.74 | 58.7 | 58.8 | 58.8 |

## UI

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 6 | 6 | 6 | 6 |
| CPU, % of one core | 0.46 | 0 | 1.58 | 12.39 |
| CPU, % of all 16 logical | 0.03 | 0 | 0.1 | 0.77 |
| Private bytes, MB | 743.68 | 743.2 | 750.2 | 750.2 |
| Private working set, MB | 254.57 | 252.7 | 265 | 265.1 |
| Working set (shared pages counted per process), MB | 490.99 | 489.1 | 501.4 | 501.5 |
| Threads | 166.57 | 167 | 167 | 167 |
| Handles | 4297.73 | 4296 | 4322 | 4322 |
| Disk read, KB/s | 0.11 | 0 | 0.7 | 2.4 |
| Disk write, KB/s | 0.91 | 0 | 0.7 | 95 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 104.5 | 104.5 | 104.5 | 104.5 |
| GPU shared memory, MB | 2.7 | 2.7 | 2.7 | 2.7 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| wardogsclient-win64-shipping CPU, % of all 16 logical | 41.7 | 38.61 | 58.51 | 66.52 |
| wardogsclient-win64-shipping GPU 3D, % | 81.74 | 85.03 | 89.14 | 91.35 |
| wardogsclient-win64-shipping private bytes, MB | 21585.34 | 21703.4 | 22129.3 | 22304.3 |
| System CPU time, % | 57.95 | 56.16 | 78.21 | 85.82 |
| System CPU utility, % (Task Manager figure, uncapped) | 85.85 | 81.53 | 108.83 | 126.86 |
| System GPU 3D, busiest engine, % | 88.78 | 91.67 | 96.32 | 97.89 |
| System GPU video encode, busiest engine, % | 15.43 | 15.38 | 16.12 | 17.94 |
| This sampler, % of one core | 5.31 | 3.16 | 17.3 | 66.38 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| MedalEncoder (20096) | main | recorder | 18.17 | 66.38 | 932.3 | 358.3 | 529.6 | 20.2 | 1.63 |
| Medal (18280) | gpu-process | ui | 0.19 | 10.56 | 260.1 | 17.2 | 104.5 | 0 | 0 |
| Medal (18440) | renderer | ui | 0.17 | 12.39 | 210.2 | 117.8 | 0 | 0 | 0 |
| Medal (4592) | main | ui | 0.1 | 3.16 | 224.8 | 101.4 | 0 | 0 | 0 |
| MedalSteamUtils (428) | main | recorder | 0.09 | 1.58 | 59.1 | 12.7 | 0 | 0 | 0 |
| Medal (11588) | utility (AudioService) | ui | 0 | 0 | 10.5 | 0.8 | 0 | 0 | 0 |
| crashpad_handler (20784) | main | recorder | 0 | 0 | 1.6 | 0.3 | 0 | 0 | 0 |
| conhost (20132) | main | recorder | 0 | 0 | 1.2 | 0.2 | 0 | 0 | 0 |
| Medal (17688) | crashpad-handler | ui | 0 | 0 | 9.2 | 0.2 | 0 | 0 | 0 |
| Medal (6532) | utility (NetworkService) | ui | 0 | 0 | 28.8 | 17.2 | 0 | 0 | 0 |
| conhost (22040) | main | recorder | 0 | 0 | 1.2 | 0.8 | 0 | 0 | 0 |

CPU check: the OS charged 21.7 CPU-seconds over 121 s to the 11 processes alive throughout, 17.96% of one core; the samples average 18.72%.
