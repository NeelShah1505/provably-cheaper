| strategy | embedder | hit rate (should-hit) | false-hit rate | false hits | exact | semantic | $ saved | $ of false hits |
|---|---|---|---|---|---|---|---|---|
| v2 @ 0.70 | bge-small-en-v1.5 (onnx, mean-pooled) | 70.5% | 0.0% | 0 | 15 | 16 | $0.0133 | $0.0000 |
| v2 @ 0.75 | bge-small-en-v1.5 (onnx, mean-pooled) | 70.5% | 0.0% | 0 | 15 | 16 | $0.0133 | $0.0000 |
| v2 @ 0.80 | bge-small-en-v1.5 (onnx, mean-pooled) | 70.5% | 0.0% | 0 | 15 | 16 | $0.0133 | $0.0000 |
| v2 @ 0.85 | bge-small-en-v1.5 (onnx, mean-pooled) | 68.2% | 0.0% | 0 | 15 | 15 | $0.0128 | $0.0000 |
| v2 @ 0.90 | bge-small-en-v1.5 (onnx, mean-pooled) | 65.9% | 0.0% | 0 | 15 | 14 | $0.0123 | $0.0000 |
| v2 @ 0.95 | bge-small-en-v1.5 (onnx, mean-pooled) | 52.3% | 0.0% | 0 | 15 | 8 | $0.0097 | $0.0000 |

Per category (correct / cases):

| strategy | context | exact | format | near_duplicate | nondeterministic | paraphrase | personal | quality_tier | time_sensitive |
|---|---|---|---|---|---|---|---|---|---|
| v2 @ 0.70 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 16/28 | 6/6 | 6/6 | 6/6 |
| v2 @ 0.75 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 16/28 | 6/6 | 6/6 | 6/6 |
| v2 @ 0.80 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 16/28 | 6/6 | 6/6 | 6/6 |
| v2 @ 0.85 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 15/28 | 6/6 | 6/6 | 6/6 |
| v2 @ 0.90 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 14/28 | 6/6 | 6/6 | 6/6 |
| v2 @ 0.95 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 8/28 | 6/6 | 6/6 | 6/6 |
