| strategy | embedder | hit rate (should-hit) | false-hit rate | false hits | exact | semantic | $ saved | $ of false hits |
|---|---|---|---|---|---|---|---|---|
| legacy | bge-small-en-v1.5 (onnx, mean-pooled) | 97.7% | 50.4% | 60 | 35 | 68 | $0.0185 | $0.0353 |
| v2 | bge-small-en-v1.5 (onnx, mean-pooled) | 68.2% | 0.0% | 0 | 15 | 15 | $0.0128 | $0.0000 |

Per category (correct / cases):

| strategy | context | exact | format | near_duplicate | nondeterministic | paraphrase | personal | quality_tier | time_sensitive |
|---|---|---|---|---|---|---|---|---|---|
| legacy | 3/10 | 12/12 | 4/5 | 6/42 | 2/4 | 27/28 | 2/6 | 3/6 | 0/6 |
| v2 | 10/10 | 11/12 | 5/5 | 42/42 | 4/4 | 15/28 | 6/6 | 6/6 | 6/6 |
