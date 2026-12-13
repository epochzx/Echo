# medal benchmark, 2026-12-13 17:16

300 samples over 300 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

Measured: processes with paths like `*\AppData\Local\Medal\*`, and their descendants; UI is names matching `^Medal$`.

## Conditions

- app version: 2650.738.1
- audio: allPcAudio, mic on
- bitrate: 50M
- clip length, s: 30
- data and cache, MB: 1357
- encoder: GPU, H265, NVIDIA GeForce RTX 5070 Ti
- fps: 60 VFR
- game: cod
- overlay: off
- program files, MB: 1942
- recorder version: 2650.4361.1
- resolution: QHD
- state (intended): buffering in the background

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 10.9 | 11 | 11 | 11 |
| CPU, % of one core | 16.45 | 15.72 | 26.43 | 91.64 |
| CPU, % of all 16 logical | 1.03 | 0.98 | 1.65 | 5.73 |
| Private bytes, MB | 1622.63 | 1623.2 | 1630.6 | 1632.4 |
| Private working set, MB | 882.59 | 884.2 | 890.3 | 891.9 |
| Working set (shared pages counted per process), MB | 1566.17 | 1572.8 | 1579 | 1580.6 |
| Threads | 333.17 | 334 | 336 | 337 |
| Handles | 6841.09 | 6856 | 6882 | 6895 |
| Disk read, KB/s | 775.79 | 0 | 4.2 | 229462.3 |
| Disk write, KB/s | 1252.1 | 0 | 82.2 | 367041.4 |
| GPU 3D, % (summed over engines) | 1.58 | 1.58 | 1.65 | 2.93 |
| GPU video encode, % (summed over engines) | 20.71 | 20.65 | 21.51 | 31.36 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 521.6 | 521.4 | 523.2 | 523.2 |
| GPU shared memory, MB | 72.36 | 76.6 | 77.4 | 77.4 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 4.9 | 5 | 5 | 5 |
| CPU, % of one core | 16.04 | 15.56 | 26.34 | 91.64 |
| CPU, % of all 16 logical | 1 | 0.97 | 1.65 | 5.73 |
| Private bytes, MB | 999.75 | 1000.5 | 1008.8 | 1008.8 |
| Private working set, MB | 509.78 | 511.4 | 516.9 | 517 |
| Working set (shared pages counted per process), MB | 692.71 | 695 | 700.5 | 700.6 |
| Threads | 148.6 | 149 | 151 | 152 |
| Handles | 2794.93 | 2803 | 2820 | 2856 |
| Disk read, KB/s | 611.21 | 0 | 0.2 | 183347.5 |
| Disk write, KB/s | 1222.56 | 0 | 0 | 366758.4 |
| GPU 3D, % (summed over engines) | 1.58 | 1.58 | 1.65 | 2.93 |
| GPU video encode, % (summed over engines) | 20.71 | 20.65 | 21.51 | 31.36 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 356.8 | 356.8 | 356.8 | 356.8 |
| GPU shared memory, MB | 59.4 | 59.5 | 59.6 | 59.6 |

## UI

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 6 | 6 | 6 | 6 |
| CPU, % of one core | 0.41 | 0 | 1.58 | 29.49 |
| CPU, % of all 16 logical | 0.03 | 0 | 0.1 | 1.84 |
| Private bytes, MB | 622.89 | 622 | 636.7 | 641.7 |
| Private working set, MB | 372.81 | 372.4 | 386.7 | 391.9 |
| Working set (shared pages counted per process), MB | 873.46 | 877.3 | 895.3 | 900.5 |
| Threads | 184.57 | 185 | 185 | 186 |
| Handles | 4046.16 | 4059 | 4075 | 4081 |
| Disk read, KB/s | 164.58 | 0 | 4.2 | 46114.8 |
| Disk write, KB/s | 29.53 | 0 | 82.2 | 3018.6 |
| GPU 3D, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video encode, % (summed over engines) | 0 | 0 | 0 | 0 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 164.76 | 164.5 | 166.4 | 166.4 |
| GPU shared memory, MB | 12.9 | 17.1 | 17.7 | 17.7 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| cod CPU, % of all 16 logical | no data | | | |
| cod GPU 3D, % | no data | | | |
| cod private bytes, MB | no data | | | |
| System CPU time, % | 41.93 | 40.04 | 55.91 | 89.55 |
| System CPU utility, % (Task Manager figure, uncapped) | 57.78 | 53.01 | 75.74 | 114.15 |
| System GPU 3D, busiest engine, % | 96.07 | 96.37 | 97.81 | 137.97 |
| System GPU video encode, busiest engine, % | 10.59 | 10.43 | 11.21 | 15.98 |
| This sampler, % of one core | 9.65 | 3.11 | 72.63 | 147.58 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| MedalEncoder (30860) | main | recorder | 15.99 | 91.64 | 925.9 | 491.4 | 356.8 | 20.71 | 1.58 |
| Medal (34224) | main | ui | 0.17 | 6.19 | 184.7 | 133.4 | 0 | 0 | 0 |
| Medal (23680) | renderer | ui | 0.12 | 29.49 | 142.8 | 127.3 | 0 | 0 | 0 |
| Medal (19996) | gpu-process | ui | 0.09 | 5.98 | 250.9 | 81.4 | 164.8 | 0 | 0 |
| MedalSteamUtils (26832) | main | recorder | 0.05 | 1.58 | 69.8 | 15.7 | 0 | 0 | 0 |
| Medal (15144) | utility (NetworkService) | ui | 0.03 | 1.58 | 24.9 | 20 | 0 | 0 | 0 |
| crashpad_handler (8612) | main | recorder | 0 | 0 | 1.6 | 1.1 | 0 | 0 | 0 |
| conhost (25432) | main | recorder | 0 | 0 | 1.2 | 0.8 | 0 | 0 | 0 |
| Medal (34704) | utility (AudioService) | ui | 0 | 0 | 10.3 | 5.9 | 0 | 0 | 0 |
| Medal (9812) | crashpad-handler | ui | 0 | 0 | 9.3 | 4.8 | 0 | 0 | 0 |
| conhost (17272) | main | recorder | 0 | 0 | 1.2 | 0.8 | 0 | 0 | 0 |

CPU check: the OS charged 51.1 CPU-seconds over 301 s to the 11 processes alive throughout, 16.98% of one core; the samples average 16.45%.
