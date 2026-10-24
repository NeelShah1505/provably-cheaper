| strategy | embedder | hit rate (should-hit) | false-hit rate | false hits | exact | semantic | $ saved | $ of false hits |
|---|---|---|---|---|---|---|---|---|
| legacy | bge-small-en-v1.5 (onnx, mean-pooled) | 97.7% | 50.4% | 60 | 35 | 68 | $0.0185 | $0.0344 |

Per category (correct / cases):

| strategy | context | exact | format | near_duplicate | nondeterministic | paraphrase | personal | quality_tier | time_sensitive |
|---|---|---|---|---|---|---|---|---|---|
| legacy | 3/10 | 12/12 | 4/5 | 6/42 | 2/4 | 27/28 | 2/6 | 3/6 | 0/6 |
