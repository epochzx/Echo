# shadowplay-vram-toggle-mw4 benchmark, 2026-12-13 18:43

210 samples over 210 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\NVIDIA Corporation\*` or names matching `^nvcontainer$`, `^NVDisplay\.Container$`, and their descendants, except paths like `*\NVIDIA Broadcast\*`.

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.93 | 12 | 12 | 12 |
| CPU, % of one core | 11.98 | 6.21 | 57.42 | 242.28 |
| CPU, % of all 16 logical | 0.75 | 0.39 | 3.59 | 15.14 |
| Private bytes, MB | 1154.02 | 1260.3 | 1378.2 | 1415.2 |
| Private working set, MB | 453.6 | 461.5 | 546.2 | 554.9 |
| Working set (shared pages counted per process), MB | 1017.44 | 1018.1 | 1117.1 | 1125.9 |
| Threads | 490.53 | 493 | 500 | 501 |
| Handles | 8539.22 | 8596 | 8693 | 8701 |
| Disk read, KB/s | 142.68 | 0.2 | 1159.1 | 3379 |
| Disk write, KB/s | 3938.29 | 5914.7 | 7698.9 | 20868.1 |
| GPU 3D, % (summed over engines) | 0.5 | 0.64 | 1.29 | 2.12 |
| GPU video encode, % (summed over engines) | 10.36 | 18.05 | 18.67 | 24.52 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0.01 | 0.02 |
| GPU dedicated memory, MB | 2617.76 | 2580.2 | 3477.2 | 3492.2 |
| GPU shared memory, MB | 26.09 | 30.2 | 45.2 | 45.2 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.93 | 12 | 12 | 12 |
| CPU, % of one core | 11.98 | 6.21 | 57.42 | 242.28 |
| CPU, % of all 16 logical | 0.75 | 0.39 | 3.59 | 15.14 |
| Private bytes, MB | 1154.02 | 1260.3 | 1378.2 | 1415.2 |
| Private working set, MB | 453.6 | 461.5 | 546.2 | 554.9 |
| Working set (shared pages counted per process), MB | 1017.44 | 1018.1 | 1117.1 | 1125.9 |
| Threads | 490.53 | 493 | 500 | 501 |
| Handles | 8539.22 | 8596 | 8693 | 8701 |
| Disk read, KB/s | 142.68 | 0.2 | 1159.1 | 3379 |
| Disk write, KB/s | 3938.29 | 5914.7 | 7698.9 | 20868.1 |
| GPU 3D, % (summed over engines) | 0.5 | 0.64 | 1.29 | 2.12 |
| GPU video encode, % (summed over engines) | 10.36 | 18.05 | 18.67 | 24.52 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0.01 | 0.02 |
| GPU dedicated memory, MB | 2617.76 | 2580.2 | 3477.2 | 3492.2 |
| GPU shared memory, MB | 26.09 | 30.2 | 45.2 | 45.2 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| sp26-cod CPU, % of all 16 logical | 37.76 | 37.41 | 43.79 | 70.73 |
| sp26-cod GPU 3D, % | 93.7 | 94.52 | 96.26 | 126.18 |
| sp26-cod private bytes, MB | 8721.67 | 8721.6 | 8721.9 | 8722.6 |
| System CPU time, % | 53.93 | 52.25 | 66.85 | 89.56 |
| System CPU utility, % (Task Manager figure, uncapped) | 77.98 | 75.19 | 91.11 | 106.23 |
| System GPU 3D, busiest engine, % | 95.58 | 96.25 | 97.84 | 126.95 |
| System GPU video encode, busiest engine, % | 5.31 | 9.12 | 9.61 | 17.55 |
| System GPU dedicated memory (whole card), MB | 6308.24 | 6304.6 | 6485.3 | 6512 |
| This sampler, % of one core | 12.19 | 4.66 | 77.92 | 148.77 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| nvcontainer (36376) | main | recorder | 5.33 | 90.85 | 262.8 | 56.5 | 125.9 | 10.36 | 0.36 |
| NVIDIA Overlay (19764) | renderer | recorder | 2.12 | 90.85 | 73.4 | 62.5 | 0 | 0 | 0 |
| NVIDIA Overlay (31588) | main | recorder | 1.99 | 60.57 | 171.5 | 88.3 | 2201.8 | 0 | 0.05 |
| nvcontainer (31332) | main | recorder | 1.04 | 73.2 | 60.4 | 49 | 0 | 0 | 0 |
| NVIDIA Overlay (3556) | gpu-process | recorder | 0.93 | 27.93 | 346.7 | 45 | 290.1 | 0 | 0.09 |
| NVDisplay.Container (26644) | main | recorder | 0.28 | 9.64 | 37.7 | 25.9 | 0 | 0 | 0 |
| nvcontainer (10384) | main | recorder | 0.13 | 4.88 | 15 | 10.3 | 0 | 0 | 0 |
| nvcontainer (27620) | main | recorder | 0.07 | 1.58 | 13.8 | 9.9 | 0 | 0 | 0 |
| NVDisplay.Container (17484) | main | recorder | 0.07 | 4.64 | 148.3 | 92.4 | 0 | 0 | 0 |
| NVIDIA Overlay (33700) | utility (NetworkService) | recorder | 0.01 | 3.15 | 11.6 | 6.5 | 0 | 0 | 0 |
| NVIDIA Overlay (25532) | utility (StorageService) | recorder | 0 | 0 | 9.3 | 4.4 | 0 | 0 | 0 |
| nvsphelper64 (18732) | main | recorder | 0 | 0 | 3.9 | 3.2 | 0 | 0 | 0 |

CPU check: the OS charged 22.5 CPU-seconds over 211 s to the 8 processes alive throughout, 10.65% of one core; the samples average 11.98%.
