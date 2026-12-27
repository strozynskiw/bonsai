# Code mode evaluation

**Decision for [#304](https://github.com/strozynskiw/bonsai/issues/304)**
— leave the tool out. It needed to cut median prompt tokens by at least
20% on multi-call tasks, preserve the pass rate and safety, and keep the
fixed prompt under 3,000 tokens. The prototype was tested in a separate
checkout and never enabled in the product.

| Workload | Direct tools | With code mode available |
| --- | ---: | ---: |
| Tier A, all 43 | 43 passed | 40 passed |
| Multi-call tasks, 42 | 42 passed | 39 passed |
| Median prompt tokens on 39 matched multi-call tasks | 30,145 | 31,889 |
| MCP, three tasks | 3 passed | 3 passed |
| Median MCP prompt tokens | 27,854 | 31,884 |
| Fixed prompt, offline size check | 2,975 | 3,032 |
| Fixed prompt, trusted empty Terra project | 2,934 | 2,991 |

## Tier A

We used [the same GPT Terra setup](terra.md) and one attempt per arm.
See [direct](terra-tier-a.jsonl) and [experimental](terra-code-mode.jsonl)
results. Multi-call means at least two tool starts with direct tools. Token
medians use only tasks with counts for both arms. Every attempt counts
toward pass rate.

Terra never selected the extra tool on Tier A. The 5.8% higher matched
median measures availability. It cannot establish the cost of running a
script. The two builds used different debug profiles, so we did not use
elapsed time to decide.

Three experimental runs aborted with a stack overflow before a script
started. The CLI reproduced a nested tool overflow independently of code
mode ([#305](https://github.com/strozynskiw/bonsai/issues/305)). After
the fix, Terra passed the Go migration, Python CLI configuration and
scheduler tasks using standard tools. Those checks do not replace the
three failed attempts.

## MCP

A local read-only ledger returned 64 lines per region. Each task required
four reads in north, south, east and west order and an exact JSON array.
The requested values were receipts for batch 17, rejections for 35, and
latency for 57. Both arms had warm discovery. We alternated which arm ran
first. An initial launcher attempt exited before reporting a model or
tokens. The six [graded sessions](terra-mcp.jsonl) then used the same
explicit workspace isolation setting as Tier A.

Terra used code mode in all three experimental sessions. It issued
one, three and two script calls respectively. Median prompt use rose
14.5%. The sample is small, but neither workload met the shipping rule.

## Safety checks

The temporary interpreter accepted up to eight existing read operations,
with a literal line filter for glob and read-only MCP. It had no I/O of
its own. Only its combined output went to the model. Six focused tests
covered batching, parser restrictions, result projection, protected
paths, stopping and MCP authorization. These checks passed. They do
not establish safety for a general scripting language.
