# shadowplay-off-mw4 benchmark, 2026-12-13 17:39

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\NVIDIA Corporation\*` or names matching `^nvcontainer$`, `^NVDisplay\.Container$`, and their descendants, except paths like `*\NVIDIA Broadcast\*`.

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 1.06 | 0 | 4.67 | 25.12 |
| CPU, % of all 16 logical | 0.07 | 0 | 0.29 | 1.57 |
| Private bytes, MB | 1043.3 | 1043.5 | 1045.6 | 1045.7 |
| Private working set, MB | 341.03 | 341.1 | 341.9 | 341.9 |
| Working set (shared pages counted per process), MB | 884.57 | 885.4 | 886.6 | 887.9 |
| Threads | 471.33 | 471 | 474 | 474 |
| Handles | 9366.09 | 9382 | 9391 | 9406 |
| Disk read, KB/s | 2.65 | 0 | 10.8 | 33.2 |
| Disk write, KB/s | 1.42 | 0 | 5.8 | 16.8 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 5698.25 | 5698.2 | 5698.3 | 5698.3 |
| GPU shared memory, MB | 12.55 | 1 | 24.1 | 24.1 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 11.95 | 12 | 12 | 12 |
| CPU, % of one core | 1.06 | 0 | 4.67 | 25.12 |
| CPU, % of all 16 logical | 0.07 | 0 | 0.29 | 1.57 |
| Private bytes, MB | 1043.3 | 1043.5 | 1045.6 | 1045.7 |
| Private working set, MB | 341.03 | 341.1 | 341.9 | 341.9 |
| Working set (shared pages counted per process), MB | 884.57 | 885.4 | 886.6 | 887.9 |
| Threads | 471.33 | 471 | 474 | 474 |
| Handles | 9366.09 | 9382 | 9391 | 9406 |
| Disk read, KB/s | 2.65 | 0 | 10.8 | 33.2 |
| Disk write, KB/s | 1.42 | 0 | 5.8 | 16.8 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 5698.25 | 5698.2 | 5698.3 | 5698.3 |
| GPU shared memory, MB | 12.55 | 1 | 24.1 | 24.1 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| cod CPU, % of all 16 logical | no data | | | |
| cod GPU 3D, % | no data | | | |
| cod private bytes, MB | no data | | | |
| System CPU time, % | 40.78 | 39.33 | 52.06 | 87.99 |
| System CPU utility, % (Task Manager figure, uncapped) | 56.44 | 52.63 | 72.98 | 86.74 |
| System GPU 3D, busiest engine, % | 96.25 | 96.28 | 97.93 | 123.3 |
| System GPU video encode, busiest engine, % | 0 | 0 | 0 | 0 |
| This sampler, % of one core | 10.16 | 3.14 | 83.42 | 151.51 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| NVDisplay.Container (3088) | main | recorder | 0.35 | 4.86 | 40.7 | 8.6 | 0 | 0 | 0 |
| nvcontainer (10836) | main | recorder | 0.21 | 25.12 | 87.8 | 61.7 | 0 | 0 | 0 |
| NVIDIA Overlay (22092) | main | recorder | 0.13 | 3.15 | 176.4 | 90.8 | 5367.6 | 0 | 0 |
| nvcontainer (10792) | main | recorder | 0.11 | 4.63 | 26.2 | 9.2 | 0 | 0 | 0 |
| NVIDIA Overlay (20284) | gpu-process | recorder | 0.09 | 4.71 | 409.7 | 61.2 | 330.6 | 0 | 0 |
| nvcontainer (26736) | main | recorder | 0.05 | 4.73 | 17.5 | 11.4 | 0 | 0 | 0 |
| NVDisplay.Container (6908) | main | recorder | 0.05 | 4.73 | 163.4 | 8.2 | 0 | 0 | 0 |
| NVIDIA Overlay (32656) | utility (NetworkService) | recorder | 0.04 | 3.14 | 11.9 | 6.2 | 0 | 0 | 0 |
| NVIDIA Overlay (31824) | renderer | recorder | 0.02 | 3.15 | 83.6 | 70.4 | 0 | 0 | 0 |
| nvsphelper64 (32268) | main | recorder | 0.01 | 1.55 | 3.9 | 3.2 | 0 | 0 | 0 |
| NVIDIA Overlay (8028) | utility (StorageService) | recorder | 0 | 0 | 9.1 | 4.3 | 0 | 0 | 0 |
| nvcontainer (4584) | main | recorder | 0 | 0 | 13 | 6 | 0 | 0 | 0 |

CPU check: the OS charged 1.8 CPU-seconds over 301 s to the 8 processes alive throughout, 0.6% of one core; the samples average 1.06%.
