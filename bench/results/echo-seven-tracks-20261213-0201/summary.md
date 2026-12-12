# echo-seven-tracks benchmark, 2026-12-13 02:01

180 samples over 180 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\Replay\target\release\echo-recorder.exe`, and their descendants.

## Conditions

- capture: 1440p 60 fps 50 Mbps h265, target hybrid recording the game window, pc audio all with discord apart, mic on: seven sound tracks
- note: recorder started 01:48, recording Wardogs; sound frames kept as Media Foundation samples

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1.92 | 2 | 2 | 2 |
| CPU, % of one core | 13.33 | 12.42 | 24.04 | 36.65 |
| CPU, % of all 16 logical | 0.83 | 0.78 | 1.5 | 2.29 |
| Private bytes, MB | 361.54 | 364.8 | 386.6 | 388.7 |
| Private working set, MB | 283.09 | 285.6 | 310.1 | 311.9 |
| Working set (shared pages counted per process), MB | 338.91 | 339.4 | 366.5 | 368.3 |
| Threads | 24.06 | 25 | 25 | 26 |
| Handles | 761.46 | 770 | 779 | 782 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.63 | 0.66 | 0.7 | 0.78 |
| GPU video encode, % (summed over engines) | 9.64 | 10.09 | 11.25 | 11.95 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 102.6 | 102.6 | 102.6 | 102.6 |
| GPU shared memory, MB | 17.5 | 17.5 | 17.5 | 17.5 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1.92 | 2 | 2 | 2 |
| CPU, % of one core | 13.33 | 12.42 | 24.04 | 36.65 |
| CPU, % of all 16 logical | 0.83 | 0.78 | 1.5 | 2.29 |
| Private bytes, MB | 361.54 | 364.8 | 386.6 | 388.7 |
| Private working set, MB | 283.09 | 285.6 | 310.1 | 311.9 |
| Working set (shared pages counted per process), MB | 338.91 | 339.4 | 366.5 | 368.3 |
| Threads | 24.06 | 25 | 25 | 26 |
| Handles | 761.46 | 770 | 779 | 782 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.63 | 0.66 | 0.7 | 0.78 |
| GPU video encode, % (summed over engines) | 9.64 | 10.09 | 11.25 | 11.95 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 102.6 | 102.6 | 102.6 | 102.6 |
| GPU shared memory, MB | 17.5 | 17.5 | 17.5 | 17.5 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| wardogsclient-win64-shipping CPU, % of all 16 logical | 42.54 | 42.99 | 49.2 | 52.98 |
| wardogsclient-win64-shipping GPU 3D, % | 32.31 | 33.06 | 37.85 | 44.52 |
| wardogsclient-win64-shipping private bytes, MB | 20204.81 | 20133.5 | 21052.8 | 21169 |
| System CPU time, % | 62.26 | 58.61 | 99.72 | 100 |
| System CPU utility, % (Task Manager figure, uncapped) | 90.89 | 85.01 | 137.79 | 138.1 |
| System GPU 3D, busiest engine, % | 36.78 | 37.39 | 42.47 | 48.96 |
| System GPU video encode, busiest engine, % | 21.71 | 21.79 | 23.03 | 26.25 |
| This sampler, % of one core | 8.36 | 4.14 | 42.79 | 75.81 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| echo-recorder (27256) | main | recorder | 13.33 | 36.65 | 360.5 | 282.4 | 102.6 | 9.64 | 0.63 |
| conhost (32532) | main | recorder | 0 | 0 | 1.2 | 0.8 | 0 | 0 | 0 |

CPU check: the OS charged 23 CPU-seconds over 181 s to the 2 processes alive throughout, 12.71% of one core; the samples average 13.33%.
