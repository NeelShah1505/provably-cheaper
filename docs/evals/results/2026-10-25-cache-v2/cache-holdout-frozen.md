| strategy | embedder | hit rate (should-hit) | false-hit rate | false hits | exact | semantic | $ saved | $ of false hits |
|---|---|---|---|---|---|---|---|---|
| legacy | bge-small-en-v1.5 (onnx, mean-pooled) | 95.0% | 50.0% | 25 | 17 | 27 | $0.0077 | $0.0137 |
| v2 | bge-small-en-v1.5 (onnx, mean-pooled) | 70.0% | 4.0% | 2 | 8 | 8 | $0.0054 | $0.0008 |

Per category (correct / cases):

| strategy | context | exact | format | near_duplicate | nondeterministic | paraphrase | personal | quality_tier | time_sensitive |
|---|---|---|---|---|---|---|---|---|---|
| legacy | 0/4 | 4/4 | 2/2 | 4/14 | 0/2 | 13/14 | 1/4 | 1/3 | 0/3 |
| v2 | 4/4 | 4/4 | 2/2 | 14/14 | 1/2 | 8/14 | 4/4 | 3/3 | 2/3 |
