# replay-viewer benchmark, 2026-12-12 03:05

120 samples over 120 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- build: ordinary profile, opt-level 3, debug checks on
- recorder: not running
- state: window open on the clips screen, 42 test clips, not touched

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 1.18 | 0 | 4.87 | 7.87 |
| CPU, % of all 16 logical | 0.07 | 0 | 0.3 | 0.49 |
| Private bytes, MB | 97.16 | 97.2 | 97.2 | 97.2 |
| Private working set, MB | 27.66 | 27.7 | 27.7 | 27.7 |
| Working set (shared pages counted per process), MB | 80.96 | 81 | 81 | 81 |
| Threads | 27.6 | 28 | 28 | 28 |
| Handles | 737.96 | 739 | 739 | 739 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 46.1 | 46.1 | 46.1 | 46.1 |
| GPU shared memory, MB | 2.4 | 2.5 | 2.5 | 2.5 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 1.18 | 0 | 4.87 | 7.87 |
| CPU, % of all 16 logical | 0.07 | 0 | 0.3 | 0.49 |
| Private bytes, MB | 97.16 | 97.2 | 97.2 | 97.2 |
| Private working set, MB | 27.66 | 27.7 | 27.7 | 27.7 |
| Working set (shared pages counted per process), MB | 80.96 | 81 | 81 | 81 |
| Threads | 27.6 | 28 | 28 | 28 |
| Handles | 737.96 | 739 | 739 | 739 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 46.1 | 46.1 | 46.1 | 46.1 |
| GPU shared memory, MB | 2.4 | 2.5 | 2.5 | 2.5 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| System CPU time, % | 8.42 | 8.14 | 13.77 | 23.49 |
| System CPU utility, % (Task Manager figure, uncapped) | 11.78 | 10.12 | 18.37 | 36.42 |
| System GPU 3D, busiest engine, % | 6.16 | 6.77 | 7.94 | 11.34 |
| System GPU video encode, busiest engine, % | 0 | 0 | 0 | 0 |
| This sampler, % of one core | 4.63 | 1.57 | 13.95 | 85.5 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| replay-viewer (20968) | main | recorder | 1.18 | 7.87 | 97.1 | 27.6 | 46.1 | 0 | 0 |

CPU check: the OS charged 1.4 CPU-seconds over 121 s to the 1 processes alive throughout, 1.16% of one core; the samples average 1.18%.
