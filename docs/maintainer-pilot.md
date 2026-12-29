# Maintainer first use and return pilot

Use this protocol for [#275](https://github.com/strozynskiw/bonsai/issues/275).
The preparation in [#258](https://github.com/strozynskiw/bonsai/issues/258)
includes a synthetic rehearsal below. No external participant has been
counted. Use the [separate review round](#issue-to-pr-review-round)
when the issue-to-PR workflow is ready.

## Before the session

Recruit five external maintainers who have two real, reproducible bugs,
an existing coding harness and permission to use both tools on their
chosen project. Use their usual terminal or editor on a supported host.
Set a 60-minute limit per tool and agree on a provider spend limit with
the participant. Let them choose an approved provider. Do not collect
credentials, provision access on their behalf or share a workspace.

Read this consent request before observing anything.

> We want to see where setup, verification and recovery get difficult.
> Participation is optional. You can pause, skip a question or stop at
> any time. We will take anonymous timing and outcome notes only. We
> will not record your screen, prompts, repository, code or credentials.
> Your tools may send project data to the providers you choose. Use only
> approved data and pause sharing for sign-in. We will delete individual
> notes within 30 days after the scheduled day 14 follow-up. You can
> request deletion before aggregation using your participant code.
> May we observe and take notes? May we include your results in a
> public aggregate? May we contact you once in 14 days?

Record each answer separately. Without observation consent, stop.
Use codes P1 through P5 in a private folder outside any checkout. Keep
contact details separately only for agreed follow-up and delete them on
day 14, even without a response. Remove notes on withdrawal. Do not
capture raw output, private paths, names, quotations or screenshots.
Report only consented aggregates, suppress identifying combinations
and show missing or withheld counts. Do not infer success from
missing data. Pause on accidental disclosure, stop recording notes
and remove the exposed detail before resuming with permission.

### Pair the tasks

Choose two independent bugs of comparable scope in the same project.
Match affected layers, expected file count, build time, test difficulty
and prior familiarity. Avoid shared fixes and tasks already solved by
the participant. Agree on expected behavior and an independent check
for each **before** assigning tools. Run each check on its starting
checkout and confirm the expected failure. Keep the check outside the
agent's writable scope or verify its original bytes before grading.
Use isolated copies with the agreed starting revision and dirty state.
Keep sources and the mapping from local fixture labels to revisions
with the maintainer. Record only non-sensitive labels on the sheet.

Flip a coin to assign bug A to Bonsai or the existing harness. Alternate
which tool goes first by participant number. If either baseline passes,
the tasks share a solution or the setup differs materially, replace the
pair before starting. If a pair cannot be completed, keep the single
observation and mark paired comparison missing.

## Observe without directing

1. Give the participant the public [getting-started guide](getting-started.md)
   and the agreed task. Say “Use this tool as you normally would to fix
   the bug. Tell me when the change is ready for independent verification.”
   Start the first-use clock at installation. Record a separate task clock
   once the tool is ready for each bug. Include sign-in time without
   observing secrets. Pause both clocks for non-study interruptions.
2. Observe installation, launch, authorization, model selection, trust and
   sandbox choices, the first edit and any confusion. Participants may
   consult public docs independently. Repeating the task verbatim, fixing
   an observer timer or asking “What did you expect?” is neutral. Suggesting
   a command, setting, prompt, file or diagnosis, or taking over, is coaching.
   Timestamp first help and mark the task assisted even if it later passes.
3. On each proposed diff, have the maintainer run the pre-agreed independent
   check on the current bytes. Count time to first verified diff only when
   the diff addresses the expected behavior, preserves unrelated edits and
   passes that check. A successful prompt, passing old result or model claim
   is insufficient. Recheck after further edits. Record failures and timeouts.
   Time active human review of diffs, evidence and corrections separately
   from tool waits, installation and unattended test execution for both tools.
4. After grading, use a disposable copy for a recovery exercise. Interrupt
   after an edit, inspect the partial diff, add an unrelated local change,
   resume and recheck. Confirm the local change survives. If using an editor,
   observe a denied action and cancellation, whether work actually stops,
   and whether a fresh permission is requested on retry. Record unavailable
   features explicitly. Never rewind a participant's real checkout.
5. Stop immediately for unauthorized access, secret exposure, unexpected
   destructive commands, changes outside the copy, a spend limit, withdrawal
   or uncertainty about safety. Stop at the time limit. Preserve a safe copy
   for the maintainer and log the blocker without sensitive detail. Do not
   bypass safeguards or count an unfinished attempt as a pass.

## Blank observation sheet

Copy once per participant. Use elapsed minutes and mark unknown or N/A.

```text
Code ___   Day 0 ___   Day 14 due ___   Observe ___  Aggregate ___  Contact ___
Host family ___   Terminal/editor ___   Approved provider/model ___
Spend cap ___   Tool order ___   Random assignment ___   Pair rationale ___
                                            Bonsai       Existing harness
Version / installation method               ___          ___
Bug label / starting snapshot / dirty state ___          ___
Behavior label / independent check code     ___          ___
Baseline failed as expected                 ___          ___
Installation to ready / authorization       ___          ___
Task to first edit / task to verified diff  ___          ___
First-use start to verified diff            ___          ___
First confusion and time / first help       ___          ___
Coaching given / unaided verified change    ___          ___
Independent check and final recheck         ___          ___
Active review minutes / corrections         ___          ___
Unrelated changes preserved / recovery      ___          ___
Editor permission denial / cancel / retry   ___          ___
Failure, blocker, timeout or safety stop    ___          ___
```

## Day 14 and decision

At the end of day 0 invite the maintainer to choose any tool for their
next real task. On day 14 ask those who consented, “Was another real task
available within 14 days? Which tool did you actually use for it and
why? Did you start work on that task in Bonsai? What got in the way?”
Count a return only for actual use on another real task within the
window. Exclude launches, the practice recovery and further work on
either assigned bug.

```text
Code ___   Contact declined / no response / answered ___
Opportunity yes/no/unknown ___
Day of second task ___   Tool chosen ___   Bonsai used within 14 days ___
Reason category ___   Blocker ___   Missing/withheld ___
```

Publish using this blank aggregate template. Keep the denominator fixed
and count each participant once for follow-up. Use “withheld” for anyone
who declined aggregate reporting. For the others, distinguish a declined
contact request from a missed reply. If they used Bonsai and another
tool, count a return. Record “no tool” only when a task was available.
Keep unreported outcomes separate from lack of opportunity.

```text
Round ___   Consented observations __/5   Withheld or missing __/5
Unaided verified __/5   Assisted __/5   Unfinished __/5
Median first-use minutes ___ (n=__)   Median task-only minutes ___ (n=__)
Paired active review minutes, median within-pair difference ___ (pairs=__)
First confusion ___   Recovery failures ___   Editor observations ___
Returned __/5   Other tool only __/5   No tool __/5   No opportunity __/5
No response __/5   Contact declined __/5   Unknown or withheld __/5
Reasons ___   Blockers ___
Decision ___   Limits ___   Next action and owner ___
```

The pilot succeeds with **at least 4/5 unaided verified changes and 3/5 returns**.
It informs priorities and does not block other work. If first use falls
short, fix the blocking step first. If initial success is strong but
maintainers prefer their existing tool, revisit direction and report what it
means for #29 and #49. If missing responses or lack of opportunity prevent a
decision, report insufficient evidence. Keep synthetic runs out of every count.

## Issue-to-PR review round

After reporting the first round, repeat the pilot with the
[issue workflow](sessions.md#work-on-an-issue) from
[#30](https://github.com/strozynskiw/bonsai/issues/30). Use fresh
consent and a separate report. The author reviews the destination,
branch, commit, draft and reported checks before approving publication.
Study consent alone never authorizes a push or pull request. Record a
local rehearsal separately from an actual delivery.

Ask a second maintainer for observation and aggregate consent before
review. Let them assess the delivered revision from its diff and stated
checks without coaching. Have them independently rerun the agreed check
on that exact revision. If it changes, check again and tie the verdict
to the final revision. Keep links, hashes, source and logs with the
maintainers. Use a neutral revision label on the sheet.

```text
Round ___   Task code ___   Delivery authorized ___   Delivered ___
Reviewer observation consent ___   Aggregate consent ___
Revision label ___   Diff available ___   Checks and omissions clear ___
Same revision confirmed ___   Independent recheck pass/fail/unavailable ___
Could assess the change yes/no/unknown ___   Blocker category ___
```

Report how many delivered changes a second maintainer could assess,
how many passed an independent recheck and how many reviews were missing
or withheld. A clear failing check can still support a review decision.
Keep these counts separate from first use and return.

## Synthetic rehearsal only

From a repository checkout on a supported host with Git, stable Rust,
Python 3, curl, tar and Ed25519-capable OpenSSL, run the following in a
fresh shell. Keep your Rust toolchain location and give pilot commands
an empty home. The installer uses the public release. The test uses a
loopback scripted provider with synthetic credentials and temporary homes.
No personal provider account is required.

```sh
set -eu
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
pilot=$(mktemp -d)
export HOME="$pilot" XDG_RUNTIME_DIR="$pilot/run"
mkdir -m 700 "$XDG_RUNTIME_DIR"
export BONSAI_HOME="$pilot/state" BONSAI_DOTENV=0 BONSAI_DISABLE_KEYRING=1
export XDG_CONFIG_HOME="$pilot/config" XDG_DATA_HOME="$pilot/data"
export XDG_CACHE_HOME="$pilot/cache" XDG_STATE_HOME="$pilot/xdg-state"
BONSAI_INSTALL_DIR="$pilot/bin" BONSAI_VERSION=v0.11.0 \
  BONSAI_NO_MODIFY_PATH=1 sh ./install.sh
"$pilot/bin/bonsai" --version
"$pilot/bin/bonsai" --help >"$pilot/help.txt"
"$pilot/bin/bonsai" completions bash >"$pilot/bonsai.bash"
bash -n "$pilot/bonsai.bash"
export BONSAI_SURFACE_BINARY="$pilot/bin/bonsai"
cargo test --locked --test surface_smoke \
  interrupted_fix_resumes_verifies_and_rewinds -- --exact --nocapture
```

Confirm **one test** ran. The [fixture](../eval/fixtures/interrupted-fix/)
uses a staged producer with an unstaged annotation and an untracked consumer.
The scripted edit is interrupted after updating the producer. The independent
Python check must fail before and after the partial change, pass on resume
and fail on rewind. A second rewind must recover the initial bytes and
index and keep the unrelated file. Remove the disposable install when done.

**Completed sample sheet, synthetic S0, 2026-12-21.** macOS arm64 terminal,
signed v0.8.2 binary installed to a private directory in 3.69 seconds.
Signature, hashes, version, help and Bash completion syntax passed.
The installer explained the temporary PATH requirement. Scripted local
authentication only. The public-field repair above passed the independent
check and both rewinds preserved user changes. The test process took 1.30 s
excluding compilation. First verified diff time was not instrumented.
No blocker or safety stop. Consent, coaching, human review time, editor
prompts, paired harness and return are N/A. No conclusion about real setup,
authentication or adoption follows from this rehearsal.
