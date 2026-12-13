# shadowplay-on-mw4 benchmark, 2026-12-13 17:32

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\NVIDIA Corporation\*` or names matching `^nvcontainer$`, `^NVDisplay\.Container$`, and their descendants, except paths like `*\NVIDIA Broadcast\*`.

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 9.97 | 7.84 | 18.89 | 90.92 |
| CPU, % of all 16 logical | 0.62 | 0.49 | 1.18 | 5.68 |
| Private bytes, MB | 1226.64 | 1212.8 | 1242.4 | 1471.5 |
| Private working set, MB | 485.34 | 533.4 | 534.2 | 551.1 |
| Working set (shared pages counted per process), MB | 1043.47 | 1092.2 | 1093.6 | 1096.3 |
| Threads | 485.11 | 486 | 491 | 491 |
| Handles | 9522.18 | 9534 | 9557 | 9568 |
| Disk read, KB/s | 709.04 | 0 | 11.3 | 207188.3 |
| Disk write, KB/s | 7300.56 | 6215.9 | 11019.7 | 215661.7 |
| GPU 3D, % (summed over engines) | 0.66 | 0.65 | 0.77 | 1.52 |
| GPU video encode, % (summed over engines) | 17.95 | 17.7 | 19.85 | 31.07 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.02 |
| GPU dedicated memory, MB | 4148.45 | 3908.9 | 4882.2 | 4897.2 |
| GPU shared memory, MB | 39.31 | 45.3 | 45.8 | 46.2 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 9.97 | 7.84 | 18.89 | 90.92 |
| CPU, % of all 16 logical | 0.62 | 0.49 | 1.18 | 5.68 |
| Private bytes, MB | 1226.64 | 1212.8 | 1242.4 | 1471.5 |
| Private working set, MB | 485.34 | 533.4 | 534.2 | 551.1 |
| Working set (shared pages counted per process), MB | 1043.47 | 1092.2 | 1093.6 | 1096.3 |
| Threads | 485.11 | 486 | 491 | 491 |
| Handles | 9522.18 | 9534 | 9557 | 9568 |
| Disk read, KB/s | 709.04 | 0 | 11.3 | 207188.3 |
| Disk write, KB/s | 7300.56 | 6215.9 | 11019.7 | 215661.7 |
| GPU 3D, % (summed over engines) | 0.66 | 0.65 | 0.77 | 1.52 |
| GPU video encode, % (summed over engines) | 17.95 | 17.7 | 19.85 | 31.07 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.02 |
| GPU dedicated memory, MB | 4148.45 | 3908.9 | 4882.2 | 4897.2 |
| GPU shared memory, MB | 39.31 | 45.3 | 45.8 | 46.2 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| cod CPU, % of all 16 logical | 0.14 | 0.1 | 0.33 | 0.33 |
| cod GPU 3D, % | 0 | 0 | 0 | 0 |
| cod private bytes, MB | 353.1 | 353.1 | 353.1 | 353.1 |
| System CPU time, % | 43.06 | 40.95 | 57.05 | 94.32 |
| System CPU utility, % (Task Manager figure, uncapped) | 59.65 | 56.83 | 79.14 | 113.64 |
| System GPU 3D, busiest engine, % | 94.56 | 96.77 | 98.25 | 136.89 |
| System GPU video encode, busiest engine, % | 9.16 | 8.97 | 10 | 20.73 |
| This sampler, % of one core | 10.65 | 3.14 | 86.38 | 146.98 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| nvcontainer (26736) | main | recorder | 7.97 | 90.92 | 419.6 | 87.2 | 228.8 | 17.95 | 0.66 |
| nvcontainer (10836) | main | recorder | 0.72 | 71.33 | 87.8 | 64.4 | 0 | 0 | 0 |
| NVDisplay.Container (3088) | main | recorder | 0.42 | 36.49 | 40.8 | 8.9 | 0 | 0 | 0 |
| NVIDIA Overlay (22092) | main | recorder | 0.28 | 17.28 | 176.8 | 90.7 | 3795.8 | 0 | 0 |
| NVIDIA Overlay (20284) | gpu-process | recorder | 0.19 | 12.57 | 187.8 | 59.9 | 123.9 | 0 | 0 |
| nvcontainer (10792) | main | recorder | 0.17 | 4.96 | 26.2 | 9.4 | 0 | 0 | 0 |
| NVIDIA Overlay (31824) | renderer | recorder | 0.11 | 14.14 | 83.9 | 70.6 | 0 | 0 | 0 |
| NVDisplay.Container (6908) | main | recorder | 0.05 | 4.87 | 163.4 | 72 | 0 | 0 | 0 |
| nvcontainer (4584) | main | recorder | 0.04 | 1.6 | 16 | 8.6 | 0 | 0 | 0 |
| NVIDIA Overlay (32656) | utility (NetworkService) | recorder | 0.01 | 1.57 | 11.3 | 6.2 | 0 | 0 | 0 |
| NVIDIA Overlay (8028) | utility (StorageService) | recorder | 0 | 0 | 9.1 | 4.3 | 0 | 0 | 0 |
| nvsphelper64 (32268) | main | recorder | 0 | 0 | 3.9 | 3.2 | 0 | 0 | 0 |

CPU check: the OS charged 25.5 CPU-seconds over 301 s to the 8 processes alive throughout, 8.48% of one core; the samples average 9.97%.
