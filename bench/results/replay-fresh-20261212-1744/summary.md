# replay-fresh benchmark, 2026-12-12 17:44

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- capture: 1440p 60 fps 50 Mbps h265, target hybrid recording the game window, pc audio all, mic on
- note: recorder started 17:43 on the build with failed starts cleaned up, measured from two minutes after

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 9.24 | 9.32 | 17.13 | 27.25 |
| CPU, % of all 16 logical | 0.58 | 0.58 | 1.07 | 1.7 |
| Private bytes, MB | 320.99 | 326.7 | 335.5 | 336 |
| Private working set, MB | 246.11 | 251.5 | 261.1 | 261.7 |
| Working set (shared pages counted per process), MB | 291.21 | 296.7 | 306.4 | 306.7 |
| Threads | 21.97 | 22 | 25 | 25 |
| Handles | 610.12 | 609 | 621 | 621 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.75 | 0.75 | 0.82 | 1.26 |
| GPU video encode, % (summed over engines) | 10.22 | 10.27 | 11.59 | 13.92 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 102.6 | 102.6 | 102.6 | 102.6 |
| GPU shared memory, MB | 17.74 | 17.5 | 18.1 | 18.1 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 9.24 | 9.32 | 17.13 | 27.25 |
| CPU, % of all 16 logical | 0.58 | 0.58 | 1.07 | 1.7 |
| Private bytes, MB | 320.99 | 326.7 | 335.5 | 336 |
| Private working set, MB | 246.11 | 251.5 | 261.1 | 261.7 |
| Working set (shared pages counted per process), MB | 291.21 | 296.7 | 306.4 | 306.7 |
| Threads | 21.97 | 22 | 25 | 25 |
| Handles | 610.12 | 609 | 621 | 621 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.75 | 0.75 | 0.82 | 1.26 |
| GPU video encode, % (summed over engines) | 10.22 | 10.27 | 11.59 | 13.92 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 102.6 | 102.6 | 102.6 | 102.6 |
| GPU shared memory, MB | 17.74 | 17.5 | 18.1 | 18.1 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| bf6 CPU, % of all 16 logical | 65.35 | 67.2 | 75.19 | 105.54 |
| bf6 GPU 3D, % | 77.81 | 84.87 | 89.99 | 105.42 |
| bf6 private bytes, MB | 15526.86 | 15607 | 15764.9 | 16115 |
| System CPU time, % | 82.73 | 84.24 | 95.79 | 100 |
| System CPU utility, % (Task Manager figure, uncapped) | 116.67 | 119.04 | 130.84 | 134.47 |
| System GPU 3D, busiest engine, % | 82.91 | 89.83 | 95.16 | 109.76 |
| System GPU video encode, busiest engine, % | 15.5 | 15.49 | 16.33 | 20.92 |
| This sampler, % of one core | 9.43 | 4.66 | 49.27 | 125.09 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| replay-recorder (12404) | main | recorder | 9.24 | 27.25 | 321 | 246.1 | 102.6 | 10.22 | 0.75 |

CPU check: the OS charged 28.2 CPU-seconds over 301 s to the 1 processes alive throughout, 9.37% of one core; the samples average 9.24%.
