# replay benchmark, 2026-12-12 00:11

120 samples over 120 s. AMD Ryzen 7 5700X 8-Core Processor (16 logical), 31.9 GB, NVIDIA GeForce RTX 5070 Ti (driver 32.0.16.2147), Microsoft Windows 11 Pro 10.0.26300.

## Conditions

- audio: none (not built)
- bitrate: 50M
- build: release, cd985fb
- clip length, s: 30
- encoder: GPU, H265, NVIDIA HEVC Encoder MFT
- fps: 60
- game: bf6
- resolution: 2560x1440 (primary monitor)
- state (intended): buffering with the buffer full; Medal was also running and encoding

## Whole app

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 4.71 | 3.2 | 10.9 | 14.16 |
| CPU, % of all 16 logical | 0.29 | 0.2 | 0.68 | 0.88 |
| Private bytes, MB | 297.82 | 298.1 | 299.1 | 299.1 |
| Private working set, MB | 224.35 | 224.7 | 225.6 | 225.6 |
| Working set (shared pages counted per process), MB | 265.88 | 266.2 | 267.1 | 267.2 |
| Threads | 19.9 | 20 | 23 | 23 |
| Handles | 543.86 | 545 | 547 | 547 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.66 | 0.66 | 0.69 | 0.77 |
| GPU video encode, % (summed over engines) | 10.67 | 10.71 | 11.44 | 13.27 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 87.6 | 87.6 | 87.6 | 87.6 |
| GPU shared memory, MB | 18.1 | 18.1 | 18.1 | 18.1 |

## Recorder (background cost)

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| Processes | 1 | 1 | 1 | 1 |
| CPU, % of one core | 4.71 | 3.2 | 10.9 | 14.16 |
| CPU, % of all 16 logical | 0.29 | 0.2 | 0.68 | 0.88 |
| Private bytes, MB | 297.82 | 298.1 | 299.1 | 299.1 |
| Private working set, MB | 224.35 | 224.7 | 225.6 | 225.6 |
| Working set (shared pages counted per process), MB | 265.88 | 266.2 | 267.1 | 267.2 |
| Threads | 19.9 | 20 | 23 | 23 |
| Handles | 543.86 | 545 | 547 | 547 |
| Disk read, KB/s | 0 | 0 | 0 | 0 |
| Disk write, KB/s | 0 | 0 | 0 | 0 |
| GPU 3D, % (summed over engines) | 0.66 | 0.66 | 0.69 | 0.77 |
| GPU video encode, % (summed over engines) | 10.67 | 10.71 | 11.44 | 13.27 |
| GPU video decode, % | 0 | 0 | 0 | 0 |
| GPU copy, % | 0 | 0 | 0 | 0 |
| GPU dedicated memory, MB | 87.6 | 87.6 | 87.6 | 87.6 |
| GPU shared memory, MB | 18.1 | 18.1 | 18.1 | 18.1 |

## Load during the run

| Metric | mean | median | p95 | max |
| --- | --- | --- | --- | --- |
| bf6 CPU, % of all 16 logical | 63.29 | 63.13 | 69.88 | 77.26 |
| bf6 GPU 3D, % | 65.11 | 64.45 | 73 | 76.34 |
| bf6 private bytes, MB | 11385.77 | 11370.4 | 11430.9 | 11458.9 |
| medalencoder CPU, % of all 16 logical | 1.41 | 1.36 | 2.27 | 3.17 |
| medalencoder GPU 3D, % | 1.39 | 1.39 | 1.43 | 1.55 |
| medalencoder private bytes, MB | 901.29 | 901.1 | 902.7 | 902.8 |
| System CPU time, % | 76.32 | 75.52 | 83.91 | 90.22 |
| System CPU utility, % (Task Manager figure, uncapped) | 109.56 | 108.84 | 116.48 | 124.18 |
| System GPU 3D, busiest engine, % | 69.43 | 68.72 | 77.36 | 80.53 |
| System GPU video encode, busiest engine, % | 15.65 | 15.64 | 16.25 | 17.3 |
| This sampler, % of one core | 8.25 | 3.21 | 31.3 | 77.89 |

## Per process (means)

| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| replay-recorder (10444) | main | recorder | 4.71 | 14.16 | 297.8 | 224.3 | 87.6 | 10.67 | 0.66 |

CPU check: the OS charged 5.9 CPU-seconds over 121 s to the 1 processes alive throughout, 4.84% of one core; the samples average 4.71%.
