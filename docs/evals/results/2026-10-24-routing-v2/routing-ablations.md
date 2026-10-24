Balanced mode. Drift: `google/gemini-2.5-flash-lite` silently loses -0.15 skill on every task. drift-5x: `openai/gpt-5-mini` loses -0.2 skill and the train split is replayed 5 times before measuring.

| strategy | mode | scenario | pass rate | quality vs best | $/req | cost vs best | cost vs passthrough | p50 ms | p95 ms | routing acc. | under | over | escalated | fallback ok | crit. downgrades |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| legacy | balanced | normal | 86.6% ±2.1 | - | $0.00505 | - | - | 1601 | 13204 | 23.5% | 22.5% | 54.0% | 0.0% | - | 4.0 |
| v2 | balanced | normal | 97.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 42.3% | 12.6% | 45.2% | 1.9% | - | 0.0 |
| v2-no-cascade | balanced | normal | 97.9% ±1.3 | - | $0.00697 | - | - | 1502 | 17871 | 40.2% | 12.2% | 47.6% | 0.6% | - | 0.0 |
| v2-no-feedback | balanced | normal | 97.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 42.9% | 12.6% | 44.5% | 1.9% | - | 0.0 |
| v2-explicit-critical | balanced | normal | 97.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 42.3% | 12.6% | 45.2% | 1.9% | - | 0.0 |
| v2-oracle-difficulty (upper bound) | balanced | normal | 99.6% ±0.6 | - | $0.00844 | - | - | 1302 | 19203 | 56.7% | 3.9% | 39.4% | 0.4% | - | 1.0 |
| v2-noisy-priors | balanced | normal | 96.7% ±1.1 | - | $0.00460 | - | - | 1502 | 19200 | 49.5% | 13.2% | 37.3% | 1.6% | - | 3.0 |
| legacy | balanced | drift | 86.4% ±2.1 | - | $0.00538 | - | - | 1752 | 14355 | 20.0% | 24.1% | 55.9% | 0.0% | - | 4.0 |
| v2 | balanced | drift | 96.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 39.2% | 15.7% | 45.2% | 1.9% | - | 0.0 |
| v2-no-cascade | balanced | drift | 96.9% ±0.7 | - | $0.00697 | - | - | 1502 | 17871 | 37.1% | 15.3% | 47.6% | 0.6% | - | 0.0 |
| v2-no-feedback | balanced | drift | 96.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 39.8% | 15.7% | 44.5% | 1.9% | - | 0.0 |
| v2-explicit-critical | balanced | drift | 96.5% ±0.6 | - | $0.00694 | - | - | 1502 | 18601 | 39.2% | 15.7% | 45.2% | 1.9% | - | 0.0 |
| v2-oracle-difficulty (upper bound) | balanced | drift | 99.2% ±1.1 | - | $0.00844 | - | - | 1302 | 19203 | 52.6% | 7.6% | 39.8% | 0.8% | - | 1.0 |
| v2-noisy-priors | balanced | drift | 95.3% ±1.2 | - | $0.00461 | - | - | 1502 | 19200 | 46.4% | 16.3% | 37.3% | 1.6% | - | 3.0 |
| legacy | balanced | drift-5x | 88.5% ±1.7 | - | $0.00522 | - | - | 1639 | 13102 | 26.8% | 21.2% | 52.0% | 0.0% | - | 4.0 |
| v2 | balanced | drift-5x | 97.1% ±0.9 | - | $0.00792 | - | - | 1502 | 19200 | 38.6% | 15.3% | 46.2% | 2.3% | - | 0.0 |
| v2-no-cascade | balanced | drift-5x | 95.5% ±0.9 | - | $0.00742 | - | - | 1502 | 19200 | 36.1% | 15.1% | 48.9% | 0.8% | - | 0.0 |
| v2-no-feedback | balanced | drift-5x | 95.1% ±1.1 | - | $0.00724 | - | - | 1502 | 18644 | 39.2% | 18.8% | 42.1% | 2.7% | - | 0.0 |
| v2-explicit-critical | balanced | drift-5x | 97.1% ±0.9 | - | $0.00792 | - | - | 1502 | 19200 | 38.6% | 15.3% | 46.2% | 2.3% | - | 0.0 |
| v2-oracle-difficulty (upper bound) | balanced | drift-5x | 99.2% ±0.5 | - | $0.00869 | - | - | 1302 | 19186 | 53.0% | 7.0% | 40.0% | 0.6% | - | 1.0 |
| v2-noisy-priors | balanced | drift-5x | 95.5% ±1.2 | - | $0.00475 | - | - | 1503 | 19200 | 47.8% | 16.3% | 35.9% | 1.9% | - | 3.0 |
