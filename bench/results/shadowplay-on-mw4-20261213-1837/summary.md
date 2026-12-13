# shadowplay-on-mw4 benchmark, 2026-12-13 18:37

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\NVIDIA Corporation\*` or names matching `^nvcontainer$`, `^NVDisplay\.Container$`, and their descendants, except paths like `*\NVIDIA Broadcast\*`.

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 10.38 | 7.89 | 18.64 | 111.69 |
| CPU, % of all 16 logical | 0.65 | 0.49 | 1.16 | 6.98 |
| Private bytes, MB | 1148.93 | 1148.2 | 1154.8 | 1163.2 |
| Private working set, MB | 546.79 | 548.9 | 550.8 | 563.4 |
| Working set (shared pages counted per process), MB | 1110.76 | 1111.4 | 1114.9 | 1121.7 |
| Threads | 493.22 | 491 | 501 | 502 |
| Handles | 8489.11 | 8482 | 8596 | 8605 |
| Disk read, KB/s | 716.01 | 0 | 18.4 | 206817.1 |
| Disk write, KB/s | 7365.53 | 6344.2 | 10798.2 | 216788.2 |
| GPU 3D, % (summed over engines) | 0.66 | 0.65 | 0.85 | 1.75 |
| GPU video encode, % (summed over engines) | 17.77 | 17.62 | 19.64 | 26.94 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.01 |
| GPU dedicated memory, MB | 1646.59 | 1639.7 | 1670.4 | 1685.4 |
| GPU shared memory, MB | 34.17 | 27.5 | 43.5 | 44.3 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 10.38 | 7.89 | 18.64 | 111.69 |
| CPU, % of all 16 logical | 0.65 | 0.49 | 1.16 | 6.98 |
| Private bytes, MB | 1148.93 | 1148.2 | 1154.8 | 1163.2 |
| Private working set, MB | 546.79 | 548.9 | 550.8 | 563.4 |
| Working set (shared pages counted per process), MB | 1110.76 | 1111.4 | 1114.9 | 1121.7 |
| Threads | 493.22 | 491 | 501 | 502 |
| Handles | 8489.11 | 8482 | 8596 | 8605 |
| Disk read, KB/s | 716.01 | 0 | 18.4 | 206817.1 |
| Disk write, KB/s | 7365.53 | 6344.2 | 10798.2 | 216788.2 |
| GPU 3D, % (summed over engines) | 0.66 | 0.65 | 0.85 | 1.75 |
| GPU video encode, % (summed over engines) | 17.77 | 17.62 | 19.64 | 26.94 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.01 |
| GPU dedicated memory, MB | 1646.59 | 1639.7 | 1670.4 | 1685.4 |
| GPU shared memory, MB | 34.17 | 27.5 | 43.5 | 44.3 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| cod CPU, % of all 16 logical | no data | | | |
| cod GPU 3D, % | no data | | | |
| cod private bytes, MB | no data | | | |
| System CPU time, % | 42.75 | 41.09 | 54.43 | 95.16 |
| System CPU utility, % (Task Manager figure, uncapped) | 59.02 | 57.24 | 76.33 | 103.69 |
| System GPU 3D, busiest engine, % | 96.84 | 96.72 | 98.53 | 144.05 |
| System GPU video encode, busiest engine, % | 9.03 | 8.87 | 9.98 | 17.77 |
| System GPU dedicated memory (whole card), MB | 6173.36 | 6174.5 | 6268 | 6295.6 |
| This sampler, % of one core | 10.71 | 3.15 | 82.23 | 140.83 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| nvcontainer (36376) | main | recorder | 8.16 | 83.24 | 409.6 | 84.7 | 228.8 | 17.77 | 0.66 |
| nvcontainer (31332) | main | recorder | 1.23 | 94.63 | 69.7 | 60.2 | 0 | 0 | 0 |
| NVDisplay.Container (26644) | main | recorder | 0.34 | 3.15 | 37.7 | 34.5 | 0 | 0 | 0 |
| NVIDIA Overlay (31588) | main | recorder | 0.19 | 6.22 | 168.5 | 96.7 | 1264.4 | 0 | 0 |
| NVIDIA Overlay (3556) | gpu-process | recorder | 0.14 | 3.16 | 199.2 | 49.6 | 153.4 | 0 | 0 |
| nvcontainer (10384) | main | recorder | 0.13 | 3.13 | 15 | 11.6 | 0 | 0 | 0 |
| NVIDIA Overlay (19764) | renderer | recorder | 0.11 | 7.77 | 61.7 | 47.1 | 0 | 0 | 0 |
| NVDisplay.Container (17484) | main | recorder | 0.04 | 4.63 | 148.3 | 136.1 | 0 | 0 | 0 |
| nvcontainer (27620) | main | recorder | 0.02 | 1.58 | 14.7 | 12.4 | 0 | 0 | 0 |
| nvsphelper64 (18732) | main | recorder | 0.01 | 1.57 | 3.9 | 3.2 | 0 | 0 | 0 |
| NVIDIA Overlay (33700) | utility (NetworkService) | recorder | 0.01 | 1.57 | 11.6 | 6.5 | 0 | 0 | 0 |
| NVIDIA Overlay (25532) | utility (StorageService) | recorder | 0.01 | 1.55 | 9.2 | 4.3 | 0 | 0 | 0 |

CPU check: the OS charged 29.2 CPU-seconds over 301 s to the 8 processes alive throughout, 9.71% of one core; the samples average 10.38%.
