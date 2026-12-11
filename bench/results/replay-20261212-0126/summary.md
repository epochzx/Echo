# replay benchmark, 2026-12-12 01:26

120 samples over 120 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- audio: PC audio and microphone, three AAC tracks (mix, PC, mic)
- bitrate: 50M
- build: release, 56c5a6c
- clip length, s: 30
- encoder: GPU, H265, NVIDIA HEVC Encoder MFT
- fps: 60
- game: WARDOGS (WardogsClient-Win64-Shipping)
- resolution: 2560x1440 (primary monitor)
- state (intended): buffering with the buffer full; Medal was also running and buffering the same game

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 7.6 | 7.76 | 12.61 | 22.87 |
| CPU, % of all 16 logical | 0.48 | 0.48 | 0.79 | 1.43 |
| Private bytes, MB | 334.96 | 335.3 | 336.8 | 337.8 |
| Private working set, MB | 261.35 | 261.9 | 263.1 | 264.4 |
| Working set (shared pages counted per process), MB | 307 | 307.5 | 308.8 | 310 |
| Threads | 20.5 | 20 | 22 | 22 |
| Handles | 644.31 | 644 | 648 | 648 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.73 | 0.74 | 0.78 | 0.81 |
| GPU video encode, % (summed over engines) | 10.53 | 10.6 | 11.2 | 11.84 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 87.6 | 87.6 | 87.6 | 87.6 |
| GPU shared memory, MB | 17.5 | 17.5 | 17.5 | 17.5 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 7.6 | 7.76 | 12.61 | 22.87 |
| CPU, % of all 16 logical | 0.48 | 0.48 | 0.79 | 1.43 |
| Private bytes, MB | 334.96 | 335.3 | 336.8 | 337.8 |
| Private working set, MB | 261.35 | 261.9 | 263.1 | 264.4 |
| Working set (shared pages counted per process), MB | 307 | 307.5 | 308.8 | 310 |
| Threads | 20.5 | 20 | 22 | 22 |
| Handles | 644.31 | 644 | 648 | 648 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.73 | 0.74 | 0.78 | 0.81 |
| GPU video encode, % (summed over engines) | 10.53 | 10.6 | 11.2 | 11.84 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 87.6 | 87.6 | 87.6 | 87.6 |
| GPU shared memory, MB | 17.5 | 17.5 | 17.5 | 17.5 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| wardogsclient-win64-shipping CPU, % of all 16 logical | 49.56 | 49.04 | 61.17 | 70.05 |
| wardogsclient-win64-shipping GPU 3D, % | 80.14 | 81.71 | 85.06 | 90.57 |
| wardogsclient-win64-shipping private bytes, MB | 21831.43 | 21843.4 | 22157.8 | 22268.1 |
| medalencoder CPU, % of all 16 logical | 1.33 | 1.34 | 2.07 | 3.21 |
| medalencoder GPU 3D, % | 1.62 | 1.62 | 1.65 | 2.23 |
| medalencoder private bytes, MB | 930.79 | 931.1 | 931.3 | 931.3 |
| System CPU time, % | 65.21 | 64.4 | 80.84 | 91.79 |
| System CPU utility, % (Task Manager figure, uncapped) | 96.31 | 95.25 | 115.48 | 126.92 |
| System GPU 3D, busiest engine, % | 84.63 | 86 | 89.66 | 95.86 |
| System GPU video encode, busiest engine, % | 15.63 | 15.62 | 16.16 | 17.61 |
| This sampler, % of one core | 8.27 | 3.43 | 28.44 | 97.92 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| replay-recorder (24172) | main | recorder | 7.6 | 22.87 | 335 | 261.4 | 87.6 | 10.53 | 0.73 |

CPU check: the OS charged 9.4 CPU-seconds over 121 s to the 1 processes alive throughout, 7.74% of one core; the samples average 7.6%.
