# Interactive challenges

Seven small projects for trying bonsai the way a person uses it: in the
terminal or the browser, with follow-ups, corrections, an interruption, a plan
and approvals. [Tier A](../tier-a/README.md) covers single prompts in print mode
and compares harness changes; use that for numbers. Use this to find out what
is awkward.

It needs Python 3.11+, Node 18+ and Cargo. Nothing is downloaded.

```sh
cd eval/interactive
python3 -I arena.py preflight            # starting projects fail, answers pass
python3 -I arena.py list                 # what to type, turn by turn
python3 -I arena.py prepare rust-filter ~/arena/rust-filter
(cd ~/arena/rust-filter && bonsai)       # play the turns
python3 -I arena.py grade rust-filter ~/arena/rust-filter
```

Prepare a project outside this repository, or bonsai also reads this
repository's instructions. Playing the turns spends provider quota; everything
else is offline. `grade` works on a copy and leaves the project alone.
`outage-log` also has a question to answer: save the reply to a file and pass it
with `--answer`.

Things to write down while playing:

- Did it ask when it should, and only then? Would you have allowed it?
- Was it always clear what it was doing, and how long it would take?
- Were there failed, repeated or needless tool calls?
- Did it say truthfully what it checked?

A task is `task.toml` (what to type), `repo/` (the start), `hidden/` (checks the
agent never sees), `solution/` (an answer that passes), `grade.sh`, and
sometimes `generate.py` for files too big to keep here. Hidden checks may only
test what the turns or the project say.
