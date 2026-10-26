**Headline** (128k window — every conversation fits):

| strategy | fact retention | critical retention | valid requests | code corrupted | images kept | token reduction | fits 200k | fits 128k | fits 32k | prefix-cache share | replay cost (cached) | replay cost (no cache) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| none | 100.0% | 100.0% | 100.0% | 0.0% | 100% | 0.0% | 100% | 100% | 83% | 77.8% | $4.283 | $29.300 |
| legacy | 34.7% | 33.3% | 100.0% | 0.0% | 100% | 71.6% | 100% | 100% | 100% | 42.4% | $7.783 | $10.100 |
| v2 | 100.0% | 100.0% | 100.0% | 0.0% | 100% | 0.3% | 100% | 100% | 100% | 77.8% | $4.275 | $29.255 |

**Under pressure** (window ≈ half of what each conversation needs, so compaction must happen):

| strategy | fact retention | critical retention | unmarked facts | valid requests | code corrupted | images kept | token reduction | fits | prefix-cache share | replay cost (cached) | replay cost (no cache) |
|---|---|---|---|---|---|---|---|---|---|---|---|
| none | 100.0% | 100.0% | 100.0% | 100.0% | 0.0% | 100% | 0.0% | 8% | 77.8% | $4.283 | $29.300 |
| legacy | 34.7% | 33.3% | 33.3% | 100.0% | 0.0% | 100% | 71.6% | 79% | 42.4% | $7.783 | $10.100 |
| v2 | 93.8% | 100.0% | 70.0% | 100.0% | 0.0% | 100% | 58.5% | 100% | 64.2% | $6.434 | $18.862 |
