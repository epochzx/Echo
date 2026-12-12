# replay-13h benchmark, 2026-12-12 17:08

600 samples over 600 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- capture: 1440p 60 fps 50 Mbps h265, target hybrid, pc audio all, mic on
- note: recorder up since 04:02 on the build of 03:54, measured from 17:20 for memory growth

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 2.11 | 2 | 3 | 3 |
| CPU, % of one core | 53.33 | 52.87 | 74.65 | 178.1 |
| CPU, % of all 16 logical | 3.33 | 3.3 | 4.67 | 11.13 |
| Private bytes, MB | 733.22 | 726.8 | 952.2 | 1039.4 |
| Private working set, MB | 456.13 | 462 | 613.2 | 701.6 |
| Working set (shared pages counted per process), MB | 518.36 | 521.7 | 714.7 | 803.2 |
| Threads | 36.77 | 34 | 59 | 61 |
| Handles | 1063.22 | 994 | 1554 | 1568 |
| Disk read, KB/s | 6.88 | 0 | 0 | 891.8 |
| Disk write, KB/s | 0 | 0 | 0 | 0.3 |
| GPU 3D, % (summed over engines) | 0.76 | 0.7 | 1.45 | 2.37 |
| GPU video encode, % (summed over engines) | 10.37 | 9.57 | 20.2 | 27.57 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.04 |
| GPU dedicated memory, MB | 318.63 | 304.7 | 407.3 | 527.3 |
| GPU shared memory, MB | 19.52 | 17.5 | 35.2 | 35.5 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 2.11 | 2 | 3 | 3 |
| CPU, % of one core | 53.33 | 52.87 | 74.65 | 178.1 |
| CPU, % of all 16 logical | 3.33 | 3.3 | 4.67 | 11.13 |
| Private bytes, MB | 733.22 | 726.8 | 952.2 | 1039.4 |
| Private working set, MB | 456.13 | 462 | 613.2 | 701.6 |
| Working set (shared pages counted per process), MB | 518.36 | 521.7 | 714.7 | 803.2 |
| Threads | 36.77 | 34 | 59 | 61 |
| Handles | 1063.22 | 994 | 1554 | 1568 |
| Disk read, KB/s | 6.88 | 0 | 0 | 891.8 |
| Disk write, KB/s | 0 | 0 | 0 | 0.3 |
| GPU 3D, % (summed over engines) | 0.76 | 0.7 | 1.45 | 2.37 |
| GPU video encode, % (summed over engines) | 10.37 | 9.57 | 20.2 | 27.57 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0.04 |
| GPU dedicated memory, MB | 318.63 | 304.7 | 407.3 | 527.3 |
| GPU shared memory, MB | 19.52 | 17.5 | 35.2 | 35.5 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| bf6 CPU, % of all 16 logical | 61.31 | 62.39 | 71.18 | 88.31 |
| bf6 GPU 3D, % | 46.51 | 45.64 | 70.05 | 100.85 |
| bf6 private bytes, MB | 13352.63 | 14507.1 | 14696.2 | 14796.9 |
| System CPU time, % | 90.51 | 91.09 | 100 | 100 |
| System CPU utility, % (Task Manager figure, uncapped) | 126.52 | 127.7 | 136.95 | 137.74 |
| System GPU 3D, busiest engine, % | 52.67 | 52.44 | 75.25 | 118.73 |
| System GPU video encode, busiest engine, % | 15.32 | 14.96 | 20.42 | 32.53 |
| This sampler, % of one core | 13.96 | 4.74 | 73.23 | 218.03 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| replay-recorder (21252) | main | recorder | 52.29 | 178.1 | 706.6 | 439.7 | 304.7 | 9.28 | 0.68 |
| replay_recorder-0d59c533f16cd781 (29060) | main | recorder | 5.09 | 38.8 | 216.6 | 145.7 | 94 | 9.53 | 0.66 |
| replay_recorder-0d59c533f16cd781 (14888) | main | recorder | 18.27 | 43.49 | 110.2 | 42.6 | 149.1 | 3.81 | 0.32 |
| conhost (28440) | main | recorder | 0 | 0 | 1.2 | 0.1 | 0 | 0 | 0 |

CPU check: the OS charged 314.3 CPU-seconds over 601 s to the 2 processes alive throughout, 52.29% of one core; the samples average 53.33%.
