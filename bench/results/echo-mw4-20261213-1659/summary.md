# echo-mw4 benchmark, 2026-12-13 16:59

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\AppData\Local\Echo\*`, and their descendants; UI is names matching `^echo-viewer$`.

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1.95 | 2 | 2 | 2 |
| CPU, % of one core | 6.51 | 4.81 | 12.52 | 146.52 |
| CPU, % of all 16 logical | 0.41 | 0.3 | 0.78 | 9.16 |
| Private bytes, MB | 326.87 | 327.9 | 340.2 | 404.2 |
| Private working set, MB | 251.64 | 252.7 | 262.7 | 327.9 |
| Working set (shared pages counted per process), MB | 310.8 | 312.2 | 322.2 | 387.2 |
| Threads | 30.09 | 30 | 31 | 38 |
| Handles | 826.73 | 834 | 836 | 893 |
| Disk read, KB/s | 0.19 | 0 | 0 | 55.6 |
| Disk write, KB/s | 645.68 | 0 | 0 | 193703.6 |
| GPU 3D, % (summed over engines) | 0.72 | 0.72 | 0.77 | 1.18 |
| GPU video encode, % (summed over engines) | 10.32 | 10.25 | 11.2 | 15.91 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 132.6 | 132.6 | 132.6 | 132.6 |
| GPU shared memory, MB | 17.76 | 17.5 | 18.1 | 18.1 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1.95 | 2 | 2 | 2 |
| CPU, % of one core | 6.51 | 4.81 | 12.52 | 146.52 |
| CPU, % of all 16 logical | 0.41 | 0.3 | 0.78 | 9.16 |
| Private bytes, MB | 326.87 | 327.9 | 340.2 | 404.2 |
| Private working set, MB | 251.64 | 252.7 | 262.7 | 327.9 |
| Working set (shared pages counted per process), MB | 310.8 | 312.2 | 322.2 | 387.2 |
| Threads | 30.09 | 30 | 31 | 38 |
| Handles | 826.73 | 834 | 836 | 893 |
| Disk read, KB/s | 0.19 | 0 | 0 | 55.6 |
| Disk write, KB/s | 645.68 | 0 | 0 | 193703.6 |
| GPU 3D, % (summed over engines) | 0.72 | 0.72 | 0.77 | 1.18 |
| GPU video encode, % (summed over engines) | 10.32 | 10.25 | 11.2 | 15.91 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 132.6 | 132.6 | 132.6 | 132.6 |
| GPU shared memory, MB | 17.76 | 17.5 | 18.1 | 18.1 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| cod CPU, % of all 16 logical | no data | | | |
| cod GPU 3D, % | no data | | | |
| cod private bytes, MB | no data | | | |
| System CPU time, % | 46.58 | 41.51 | 78.78 | 84.02 |
| System CPU utility, % (Task Manager figure, uncapped) | 64.82 | 57.52 | 113.76 | 118.15 |
| System GPU 3D, busiest engine, % | 95.99 | 96.4 | 98.21 | 141.39 |
| System GPU video encode, busiest engine, % | 5.3 | 5.22 | 5.76 | 10.88 |
| This sampler, % of one core | 10.92 | 3.12 | 93.47 | 162.07 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| echo-recorder (24216) | main | recorder | 6.51 | 146.52 | 325.8 | 250.9 | 132.6 | 10.32 | 0.72 |
| conhost (4736) | main | recorder | 0 | 0 | 1.2 | 0.8 | 0 | 0 | 0 |

CPU check: the OS charged 19.5 CPU-seconds over 301 s to the 2 processes alive throughout, 6.47% of one core; the samples average 6.51%.
