#!/usr/bin/env python3
"""Scriptable loopback OpenAI-compatible model for web UI verification.

The last user message picks the behaviour:

  write <file.ext>   call the `write` tool on that file (in Ask mode this
                     waits on a permission prompt: an easy way to keep an
                     agent busy while you test parallel agents)
  plan               in plan mode, draft a two-phase plan with
                     `plan_replace_draft` (the plan canvas)
  slow               stream the answer over ~10 seconds (Stop, streaming)
  burst              stream 1,500 tiny chunks at once (event-stream load)
  huge               answer with ~24 KB (build long transcripts for paging)
  showcase           reasoning, a Git command and a formatted answer (chat styles)
  markdown sample    streamed table, code fences and long lines
  streaming code     slowly extend a wide snippet, including a split end fence
  activity showcase  background command, delegated agent, context and wait cards
  progress showcase  todo progress, a slow update, then resolved work
  ask checks         ask which verification checks to run (multiple choice)
  ask format         ask for a single report format
  inspect files      read two files, then search the scratch project
  inspect files slow pause between the read and search batches
  split showcase     replace lines in calc.py for side-by-side review
  simplify return    as a Fix on calc.py after split showcase, edit it again
  edit showcase      create two files for review (patch or separate writes)
  wide edit showcase include indented code and a long identifier in the first file
  failure showcase   finish a write, then fail; Retry continues without replay
  retry showcase     stream partial output, drop the connection, then recover
  anything else      answer at once with "Mock reply: <first words>"

After a tool result it answers "Done." so the run ends. Requests without a
`write` tool (titles, summaries) always get plain text.

Usage: mock_model.py READY_FILE   (writes the base URL, ending in /v1)
"""

import json
import re
import socket
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def server_bind(self):
        # Skip http.server's reverse-DNS lookup; loopback needs no hostname.
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.socket.bind(self.server_address)
        self.server_address = self.socket.getsockname()
        self.server_name = "127.0.0.1"
        self.server_port = self.server_address[1]


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if isinstance(part, dict))
    return ""


def has_tool(payload, name):
    return any(
        tool.get("function", {}).get("name") == name for tool in payload.get("tools") or []
    )


def is_harness_note(text):
    """bonsai's own user-role messages: runtime policy, harness guidance,
    checkpoints. They all say they are "not a user request"."""
    head = text.lstrip()
    return (
        head.startswith(("Harness note", "[Bonsai", "Behavioral contract checkpoint:"))
        or head.startswith("<<<untrusted-content")
        or "not a user request" in head[:300]
    )


def current_turn(messages):
    """The user's latest request, and whether a tool already ran after it.

    bonsai's own user-role notes (see `is_harness_note`) are skipped, so a
    checkpoint after a tool result does not count as a new request.
    """
    request, acted = "", False
    calls = {}
    for message in messages:
        role = message.get("role")
        if role == "user":
            text = text_of(message.get("content"))
            if not is_harness_note(text):
                request, acted = text, False
        elif role == "assistant":
            calls.update({call.get("id"): call.get("function", {}).get("name")
                          for call in message.get("tool_calls") or []})
        elif role == "tool" and calls.get(message.get("tool_call_id")) != "discover_tools":
            acted = True
    return request, acted


def plan(payload):
    """Return (chunks, delay_seconds) for one request."""
    messages = payload.get("messages") or []
    user, acted = current_turn(messages)
    if user.startswith("Answer these code review questions without changing files."):
        if any(has_tool(payload, name) for name in ("write", "edit", "apply_patch", "bash", "agent")):
            return [{"content": "Unexpected editing tools available."}], 0
        if not acted and has_tool(payload, "read"):
            return [{"tool_calls": [{"index": 0, "id": f"review-read-{time.time_ns()}", "type": "function",
                                     "function": {"name": "read", "arguments": json.dumps({"path": "calc.py"})}}]}], 0
        return [{"content": "Read-only review complete. The addition returns the sum of both inputs."}], 0
    if user.lower() == "streaming code":
        lines = [
            "The helper checks the file names in order.\n```python\n",
            "def check_names(paths, *, include_hidden=False, allow_empty=False, ignore_case=True, strip_spaces=True):\n",
            "    for path in paths:\n",
            "        name = path.name\n",
            "        if strip_spaces:\n",
            "            name = name.strip()\n",
            "        if not include_hidden and name.startswith('.'):\n",
            "            continue\n",
            "        if not name and not allow_empty:\n",
            "            raise ValueError('Missing name')\n",
            "        yield name.casefold() if ignore_case else name\n",
            "`", "`", "`", "\nThe original paths stay unchanged.",
        ]
        return [{"content": line} for line in lines], 0.8
    if user.lower() == "markdown sample":
        return [{"content": part} for part in [
            "## Test results\n\nThe focused checks passed on both platforms.\n\n",
            "| Platform | Check | Result | Tests |\n| --- | --- | :---: | ---: |\n",
            "| macOS | `calc.py` | **Passed** | 12 |\n| Linux | `calc.py` | **Passed** | 12 |\n\n",
            "Run the checks locally with this helper.\n\n```python\ndef run_checks():\n",
            "    return subprocess.run(['python3', '-m', 'unittest', 'discover', '-s', 'tests', '-v'], check=True)\n```\n",
            "\nTo run just the calculator tests, use this command.\n\n~~~sh\npython3 -m unittest tests.test_calc\n~~~",
        ]], 0.3
    if user.lower() in ("inspect files", "inspect files slow") and has_tool(payload, "read"):
        start = max(i for i, message in enumerate(messages)
                    if message.get("role") == "user" and text_of(message.get("content")) == user)
        used = {call["function"]["name"] for message in messages[start:]
                for call in message.get("tool_calls") or []}
        if "grep" in used:
            return [{"content": "Finished inspecting the scratch project."}], 0
        if "read" in used:
            if user.lower().endswith(" slow"):
                time.sleep(15)
            calls = [("grep", {"pattern": "def ", "path": "calc.py", "mode": "content"}),
                     ("glob", {"pattern": "*.py", "path": "."})]
        else:
            calls = [("read", {"path": "calc.py"}), ("read", {"path": "README.md"})]
        return [{"tool_calls": [
            {"index": i, "id": f"inspect-{time.time_ns()}-{i}", "type": "function",
             "function": {"name": name, "arguments": json.dumps(args)}}
            for i, (name, args) in enumerate(calls)
        ]}], 0
    if user.lower() in ("ask checks", "ask format"):
        if acted:
            return [{"content": "Answer received."}], 0
        multiple = user.lower() == "ask checks"
        args = {
            "header": "Verification" if multiple else "Report format",
            "question": "Which checks should I run?" if multiple else "How should I present the results?",
            "multi_select": multiple,
            "wait_for_answer": True,
            "options": [
                {"label": "Unit tests", "description": "Check the changed functions"},
                {"label": "Integration tests", "description": "Exercise the complete workflow"},
                {"label": "Formatting", "description": "Check for style changes"},
            ] if multiple else [{"label": "Short summary"}, {"label": "Detailed report"}],
        }
        name = "question" if has_tool(payload, "question") else "discover_tools"
        if has_tool(payload, name):
            params = args if name == "question" else {"query": "question"}
            return [{"tool_calls": [{"index": 0, "id": f"ask-{time.time_ns()}", "type": "function",
                                     "function": {"name": name, "arguments": json.dumps(params)}}]}], 0
    if user.startswith("Continue my last request after the failed run."):
        if not acted:
            name = "read" if has_tool(payload, "read") else "discover_tools"
            if has_tool(payload, name):
                previous = next((text_of(message.get("content")) for message in reversed(messages) if message.get("role") == "user" and "failure showcase" in text_of(message.get("content")).lower() and not is_harness_note(text_of(message.get("content")))), "")
                path = "archive-recovery-proof.txt" if "archive" in previous.lower() else "recovery-proof.txt"
                args = {"path": path} if name == "read" else {"query": "read"}
                return [{"tool_calls": [{"index": 0, "id": f"recovery-read-{time.time_ns()}", "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]}], 0
        return [{"content": text} for text in ["## Continuing from completed work\n\n", "The previous conversation and file changes remain available. ", "No completed tool call was replayed.\n"]], 2
    if "failure showcase" in user.lower() and not acted:
        name = "write" if has_tool(payload, "write") else "discover_tools"
        if has_tool(payload, name):
            path = "archive-recovery-proof.txt" if "archive" in user.lower() else "recovery-proof.txt"
            args = {"path": path, "content": "Completed before the provider failed.\n"} if name == "write" else {"query": "write"}
            return [{"tool_calls": [{"index": 0, "id": f"failure-write-{time.time_ns()}", "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]}], 0
    if (user.startswith("Review comments on the changes in this session.") and
            "Ask — calc.py:" in user and "comment: why does this work?" in user.lower()):
        return [{"content": "Returning `a + b` directly produces the same value "},
                {"content": "without the intermediate `result` variable."}], 0.3
    revision = (user.startswith("Review comments on the changes in this session.") and
                "Fix — calc.py:" in user and "comment: simplify return" in user.lower())
    if user.startswith("Apply the requested code review fixes."):
        revision = "calc.py" in user and 'fix: "simplify return"' in user.lower()
    if user.lower() == "split showcase" or revision:
        start = max(i for i, message in enumerate(messages)
                    if message.get("role") == "user" and text_of(message.get("content")) == user)
        calls = {call.get("function", {}).get("name") for message in messages[start:]
                 for call in message.get("tool_calls") or []
                 if call.get("id", "").startswith("split-showcase-")}
        if "write" in calls:
            if revision:
                return [{"content": "Updated `calc.py` to return the sum directly. Please review the second edit."}], 0
            return [{"content": "Open the calc.py diff to compare the changes."}], 0
        name = "write" if "read" in calls else "read"
        args = {"path": "calc.py"}
        if name == "write":
            args["content"] = "def add(a, b):\n    result = a + b\n    return result\n\ndef sub(a, b):\n    return a - b\n"
            if revision:
                args["content"] = "def add(a, b):\n    return a + b\n\ndef sub(a, b):\n    return a - b\n"
        if not has_tool(payload, name):
            if "discover_tools" in calls or not has_tool(payload, "discover_tools"):
                return [{"content": f"Unavailable tool: {name}."}], 0
            name, args = "discover_tools", {"query": name}
        return [{"tool_calls": [{"index": 0, "id": f"split-showcase-{time.time_ns()}", "type": "function",
                                 "function": {"name": name, "arguments": json.dumps(args)}}]}], 0
    if "edit showcase" in user.lower() and (has_tool(payload, "apply_patch") or has_tool(payload, "write")):
        if acted:
            return [{"content": "## Review changes\n\nOpen a file diff to review the recorded changes."}], 0
        prefix = "worktree-" if "worktree" in user.lower() else ""
        files = {
            prefix + "review-example.py": "".join(f"print('review line {n}: <script>inert</script>')\n" for n in range(1, 21)),
            prefix + "review-notes.md": "# Review notes\n\nSecond file for review.\n<button>Plain text, never an action</button>\n",
        }
        if "wide edit showcase" in user.lower():
            files[prefix + "review-example.py"] = (
                "def describe(record):\n"
                "    description = record." + "long_field_" * 14 + "value\n"
                "    return description.strip()\n"
                "\n"
                "print(describe(current_record))\n"
            )
        # The default coding profile offers write but excludes apply_patch
        # even from discovery. Exercise both files without a discovery loop.
        if has_tool(payload, "apply_patch"):
            patch = "*** Begin Patch\n"
            for path, content in files.items():
                patch += f"*** Add File: {path}\n" + "".join("+" + line for line in content.splitlines(True))
            calls = [("apply_patch", {"input": patch + "*** End Patch"})]
        else:
            calls = [("write", {"path": path, "content": content}) for path, content in files.items()]
        return [{"tool_calls": [
            {"index": i, "id": f"edit-showcase-{time.time_ns()}-{i}", "type": "function",
             "function": {"name": name, "arguments": json.dumps(args)}}
            for i, (name, args) in enumerate(calls)
        ]}], 0
    # Resume the interrupted fixture by finishing its actual todo list. A text
    # echo alone correctly fails the agent's completion check for pending work.
    resuming = False
    if user.startswith("Continue my last request after the interrupted run."):
        requests = [text_of(m.get("content")) for m in messages if m.get("role") == "user"]
        requests = [text for text in requests if not is_harness_note(text)]
        resuming = len(requests) >= 2 and "progress showcase" in requests[-2].lower()
    if ("progress showcase" in user.lower() or resuming) and (has_tool(payload, "todowrite") or has_tool(payload, "discover_tools")):
        start = max((i for i, message in enumerate(messages) if message.get("role") == "user" and not is_harness_note(text_of(message.get("content")))), default=0)
        calls = [call for message in messages[start:] for call in message.get("tool_calls") or []]
        planned = resuming or any(call.get("id", "").startswith("progress-plan-") for call in calls)
        finished = any(call.get("id", "").startswith("progress-finish-") for call in calls)
        if finished:
            return [{"content": "## Progress recorded\n\nThree tasks completed; one was cancelled. No verification workflow ran."}], 0
        if not has_tool(payload, "todowrite") and has_tool(payload, "discover_tools"):
            return [{"tool_calls": [{"index": 0, "id": f"discover-progress-{time.time_ns()}", "type": "function", "function": {"name": "discover_tools", "arguments": json.dumps({"query": "todowrite"})}}]}], 0
        states = ["completed", "completed" if planned else "in_progress", "completed" if planned else "pending", "cancelled"]
        args = {"todos": [{"content": text, "status": status} for text, status in zip(["Inspect the project", "Update the interface", "Review the changes", "Optional extra"], states)]}
        call = {"tool_calls": [{"index": 0, "id": f"progress-{'finish' if planned else 'plan'}-{time.time_ns()}", "type": "function", "function": {"name": "todowrite", "arguments": json.dumps(args)}}]}
        if resuming:
            return [call], 0
        return ([{"content": f"Working on step {n}.\n"} for n in range(1, 31)] + [call], 0.5) if planned else ([call], 0)
    if user == "inspection child":
        return [{"content": f"Inspecting scratch file {n}.\n"} for n in range(1, 41)], 0.5
    if "activity showcase" in user.lower():
        start = max((i for i, message in enumerate(messages) if message.get("role") == "user" and not is_harness_note(text_of(message.get("content")))), default=0)
        turn = messages[start:]
        calls = [call for message in turn for call in message.get("tool_calls") or []]
        completed = {call.get("function", {}).get("name") for call in calls if str(call.get("id", "")).startswith("activity-")}
        outputs = "\n".join(text_of(message.get("content")) for message in turn if message.get("role") == "tool")
        bg = re.search(r"\bbg-\d+\b", outputs)
        child = re.search(r"\bsub-\d+\b", outputs)
        if "bash" not in completed:
            name, args = "bash", {"command": "python3 -u -c 'import time\nfor n in range(1, 101):\n print(f\"background check {n}: passed <script>inert</script>\")\n time.sleep(0.5)'", "run_in_background": True}
        elif "agent" not in completed:
            name, args = "agent", {"agent": "explore", "prompt": "inspection child", "run_in_background": True}
        elif "grep" not in completed:
            name, args = "grep", {"pattern": "Reference", "path": "README.md", "mode": "content"}
        elif "tasks" not in completed and bg:
            name, args = "tasks", {"action": "tail", "task_id": bg.group()}
        elif not any(call.get("id", "").startswith("activity-wait-") for call in calls) and bg:
            name, args = "tasks", {"action": "wait", "task_id": bg.group(), "wait_seconds": 60}
        elif not any(call.get("id", "").startswith("activity-child-wait-") for call in calls) and child:
            name, args = "tasks", {"action": "wait", "task_id": child.group(), "wait_seconds": 60}
        else:
            return [{"content": "## Activity inspected\n\nThe background command and delegated agent have finished. Expand their cards to inspect recorded output. Context remains plain text."}], 0
        if not has_tool(payload, name) and has_tool(payload, "discover_tools"):
            return [{"tool_calls": [{"index": 0, "id": f"discover-activity-{time.time_ns()}", "type": "function", "function": {"name": "discover_tools", "arguments": json.dumps({"query": name})}}]}], 0
        if has_tool(payload, name):
            prefix = ("activity-child-wait" if args.get("task_id", "").startswith("sub-") else "activity-wait") if args.get("action") == "wait" else "activity"
            return [{"tool_calls": [{"index": 0, "id": f"{prefix}-{time.time_ns()}", "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]}], 0
    showcase = bool(re.search(r"\bshowcase\b", user, re.I))
    if acted:
        # Tool results are in, possibly followed by bonsai's own
        # checkpoint notes: the turn's work is done.
        if "showcase failed command" in user.lower():
            return [{"content": "The command returned **exit 1**. Its error output remains in the terminal card."}], 0
        if showcase:
            return [{"content": "## Workspace checked\n\nThe working tree has **one modified file**. Review the diff before committing.\n\n- Check the calculation in `calc.py`\n- Run the focused tests\n\n```python\ndef add(a, b):\n    return a + b\n```\n\nNo files were changed by this inspection."}], 0
        return [{"content": "Done."}], 0
    match = re.search(r"\bwrite\s+([\w./-]+\.\w+)", user)
    planning = any(message.get("role") == "system" and
                   "You are a software planning assistant." in text_of(message.get("content"))
                   for message in messages)
    wants_plan = planning and re.search(r"\bplan\b", user, re.I)
    anchored = (planning and "Stay in planning mode; project files are read-only." in user
                and '<<<untrusted-content source="plan-selection">>>' in user)
    revise = (anchored and user.startswith(("Plan revision request for ", "Revise the selected part"))
              and "Revise the selected part of the plan" in user)
    finding = (anchored and user.startswith(("Plan finding for ", "Record my comment as a plan finding"))
               and "Record my comment as a plan finding" in user)
    tool = ("plan_patch_section" if revise else "plan_findings" if finding else
            "write" if match else "plan_replace_draft" if wants_plan else "bash" if showcase else None)
    if tool and not has_tool(payload, tool) and has_tool(payload, "discover_tools"):
        call = {
            "index": 0,
            "id": f"mock-discover-{int(time.time() * 1000)}",
            "type": "function",
            "function": {"name": "discover_tools", "arguments": json.dumps({"query": tool})},
        }
        return [{"tool_calls": [call]}], 0
    if showcase and has_tool(payload, "bash"):
        command = ("python3 -c 'for n in range(1, 61): print(f\"check {n}: passed\")'"
                   if "long log" in user.lower() else "git status --short")
        if "stream log" in user.lower():
            command = "python3 -u -c 'import time\nfor n in range(1, 61):\n    print(f\"check {n}: passed\")\n    time.sleep(0.15)'"
        if "resync log" in user.lower():
            # The full result exceeds one SSE event. Keep a small initial log
            # long enough to open/focus it before the natural snapshot resync.
            command = "python3 -u -c 'import time\nfor n in range(1, 61): print(f\"check {n}: passed\")\ntime.sleep(12)\nfor n in range(61, 661): print(f\"check {n}: \" + \"passed \" * 10)\ntime.sleep(4)\nprint(\"resync log complete\")'"
        if "failed command" in user.lower():
            command = "python3 -c 'import sys,time; time.sleep(0.1); print(\"check failed: <script>inert</script>\",file=sys.stderr); sys.exit(1)'"
        call = {"index": 0, "id": f"mock-command-{int(time.time() * 1000)}", "type": "function",
                "function": {"name": "bash", "arguments": json.dumps({"command": command})}}
        return [{"reasoning_content": "I will inspect the working tree before summarizing the changes."},
                {"content": "Checking the workspace status."}, {"tool_calls": [call]}], 0
    if (revise or finding) and has_tool(payload, tool):
        comment = user.split("My comment:\n", 1)[1].split("\n\nSelected plan context:", 1)[0].rstrip()
        context = re.search(r'^\{"revision":.*$', user, re.M)
        selection = json.loads(context.group()) if context else {}
        target = selection.get("target", {})
        headings = ["Goal", "Approach", "Implementation details"]
        index = target.get("index", 1)
        heading = headings[index] if target.get("kind", "").startswith("section_") and index < len(headings) else "Approach"
        args = ({"heading": heading, "operation": "append", "text": comment} if revise else
                {"operation": "add", "severity": "minor", "issue": comment,
                 "required_fix": "Address the selected concern before implementation", "task": heading})
        call = {"index": 0, "id": f"mock-comment-{int(time.time() * 1000)}", "type": "function",
                "function": {"name": tool, "arguments": json.dumps(args)}}
        return [{"content": "Updating the plan."}, {"tool_calls": [call]}], 0
    if match and has_tool(payload, "write"):
        call = {
            "index": 0,
            "id": f"mock-write-{int(time.time() * 1000)}",
            "type": "function",
            "function": {
                "name": "write",
                "arguments": json.dumps({"path": match.group(1), "content": "written by the mock model\n"}),
            },
        }
        return [{"content": f"Writing {match.group(1)}."}, {"tool_calls": [call]}], 0
    if wants_plan and has_tool(payload, "plan_replace_draft"):
        draft = {
            "title": "Gemini transport",
            "episode_action": "new_topic",
            "sections": [
                {"heading": "Goal", "body": "Add Gemini as a fourth wire transport."},
                {"heading": "Approach", "body": "New `Protocol::GeminiGenerate` variant; reuse `provider/sse.rs`."},
                {"heading": "Implementation details", "body": "- Request DTOs in `provider/gemini.rs`\n- Map tool calls to `functionDeclarations`"},
            ],
            "tasks": [],
            "phases": [
                {"name": "Wire format", "tasks": [
                    {"id": "wire-types", "text": "Add `Protocol::GeminiGenerate` and request DTOs", "files": ["src/provider/metadata.rs", "src/provider/gemini.rs"], "status": "in_progress"},
                    {"id": "wire-messages", "text": "Translate messages and images", "files": ["src/provider/gemini.rs"], "depends_on": ["wire-types"]}]},
                {"name": "Streaming", "tasks": [{"id": "stream", "text": "Parse `streamGenerateContent` chunks", "files": ["src/provider/gemini.rs", "src/provider/sse.rs"], "depends_on": ["wire-messages"]}]},
            ],
        }
        call = {
            "index": 0,
            "id": f"mock-plan-{int(time.time() * 1000)}",
            "type": "function",
            "function": {"name": "plan_replace_draft", "arguments": json.dumps(draft)},
        }
        return [{"content": "Drafting the plan."}, {"tool_calls": [call]}], 0
    words = " ".join(user.split()[:12]) or "(empty)"
    if re.search(r"\bhuge\b", user):
        # A ~24 KB answer: a few dozen make a transcript longer than one
        # stream snapshot carries, so the UI pages earlier messages in.
        return [{"content": "huge " + "lorem ipsum " * 2000}], 0
    if re.search(r"\bburst\b", user):
        # Many tiny deltas at once, like a fast model: stresses the event stream.
        return [{"content": f"w{i} "} for i in range(1500)], 0
    if re.search(r"\bslow\b", user):
        return [{"content": f"Slow reply {i + 1}/20. "} for i in range(20)], 0.5
    latest = next((message for message in reversed(messages)
                   if message.get("role") == "user" and not is_harness_note(text_of(message.get("content")))), {})
    parts = latest.get("content")
    images = sum(part.get("type") == "image_url" for part in parts if isinstance(part, dict)) if isinstance(parts, list) else 0
    if images:
        return [{"content": f"Received {images} image{'s' if images != 1 else ''}. The image content reached the mock provider."}], 0
    return [{"content": f"Mock reply: {words}"}], 0


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, _format, *_args):
        return

    def do_GET(self):
        body = json.dumps({"data": [{"id": "mock-model"}, {"id": "mock-text-model"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        payload = json.loads(self.rfile.read(length) or b"{}")
        user, acted = current_turn(payload.get("messages") or [])
        if "failure showcase" in user.lower() and acted and (has_tool(payload, "write") or has_tool(payload, "discover_tools")):
            self.server.last_request.write_text(json.dumps(payload, indent=1))
            print('failure showcase: deliberate provider failure after the write', file=sys.stderr, flush=True)
            body = json.dumps({"error": {"type": "invalid_request_error", "message": "private-diagnostic-marker /private/mock/provider <script>inert</script>"}}).encode()
            self.close_connection = True
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
            return
        unfinished = False
        if "retry showcase" in user.lower() and payload.get("tools"):
            key = user.lower()
            attempt = self.server.retry_attempts.get(key, 0)
            self.server.retry_attempts[key] = attempt + 1
            first = attempt == 0
            if attempt == 1 and "backoff" in key:
                self.server.last_request.write_text(json.dumps(payload, indent=1))
                print('retry showcase: bounded five-second rate-limit backoff', file=sys.stderr, flush=True)
                body = json.dumps({"error":{"message":"Synthetic rate limit"}}).encode()
                self.close_connection = True
                self.send_response(429)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Retry-After", "5")
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                return
            if first:
                deltas, delay = [{"reasoning_content":"Temporary retry reasoning"}, {"content":"Temporary answer to withdraw <script>inert</script>"}], 0
                unfinished = True
            else:
                deltas, delay = [{"content":"## Recovered response\n\n"}, {"content":"Only the interrupted provider response was replaced. Earlier conversation remains available."}], 0.5
        else:
            deltas, delay = plan(payload)
        # The whole last request, for when the mock's choice needs explaining.
        self.server.last_request.write_text(json.dumps(payload, indent=1))
        # One line per request in mock.log: what came in and what went out.
        tools = sorted(t.get("function", {}).get("name", "?") for t in payload.get("tools") or [])
        roles = [m.get("role") for m in payload.get("messages") or []]
        print(json.dumps({"roles": roles[-4:], "tools": len(tools), "has_write": "write" in tools,
                          "reply": deltas}), file=sys.stderr, flush=True)
        finish = "tool_calls" if any("tool_calls" in d for d in deltas) else "stop"
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        chunks = [{"choices": [{"delta": d}]} for d in deltas]
        if not unfinished:
            chunks.append({"choices": [{"delta": {}, "finish_reason": finish}]})
            chunks.append({
                "choices": [],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 20, "total_tokens": 1020},
            })
        try:
            for chunk in chunks:
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                self.wfile.flush()
                if delay:
                    time.sleep(delay)
            if unfinished:
                # Leave time to navigate away/back during the real attempt.
                # No finish_reason or DONE: the provider retries this stream.
                time.sleep(20)
                return
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            return


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    server = Server(("127.0.0.1", 0), Handler)
    server.last_request = Path(sys.argv[1]).with_name("mock-last-request.json")
    server.retry_attempts = {}
    Path(sys.argv[1]).write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()


if __name__ == "__main__":
    main()
