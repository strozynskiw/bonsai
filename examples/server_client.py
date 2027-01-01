#!/usr/bin/env python3
"""Minimal experimental-v0 client. Python 3.10+, standard library only.

Never follows redirects with credentials; decisions are always explicit.
"""
import argparse
import http.client
import json
from pathlib import Path
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import uuid


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Do not forward Bearer material to a redirected destination."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def http_failure(error: urllib.error.HTTPError) -> str:
    """Report the protocol code without echoing arbitrary response text."""
    status = f"HTTP Error {error.code}"
    if error.headers.get("Bonsai-API-Version") != "experimental-v0":
        return status
    limit = 8 * 1024
    try:
        body = error.read(limit + 1)
        if len(body) > limit:
            return status
        code = json.loads(body)["error"]["code"]
    except (OSError, http.client.HTTPException, ValueError, RecursionError, KeyError, TypeError):
        return status
    if isinstance(code, str) and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", code):
        return f"{status}: {code}"
    return status


def print_events(response) -> None:
    """Only expose a cursor once its entire SSE frame has arrived."""
    # The server caps each JSON payload at 8 MiB. Allow room for SSE fields.
    limit = 8 * 1024 * 1024 + 1024
    frame = bytearray()
    try:
        while line := response.readline(limit + 1 - len(frame)):
            frame.extend(line)
            if len(frame) > limit:
                raise ValueError("Event frame too large")
            if line in (b"\n", b"\r\n"):
                sys.stdout.write(frame.decode("utf-8"))
                sys.stdout.flush()
                frame.clear()
    except http.client.HTTPException as error:
        raise ValueError("Incomplete event stream") from error
    if frame:
        raise ValueError("Incomplete event frame")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True, help="Explicit base URL including /api/experimental/v0")
    parser.add_argument("--token-file", required=True, type=Path)
    parser.add_argument("--request-id", default=None, help="Reuse for an identical mutation retry")
    subs = parser.add_subparsers(dest="operation", required=True)
    subs.add_parser("about")
    subs.add_parser("list")
    subs.add_parser("create")
    for operation in ("get", "resume", "artifacts"):
        subs.add_parser(operation).add_argument("session", type=int)
    interrupt = subs.add_parser("interrupt")
    interrupt.add_argument("session", type=int)
    interrupt.add_argument("--run-id", help="Stop only this run. Omit to interrupt the loaded session")
    message = subs.add_parser("message")
    message.add_argument("session", type=int)
    message.add_argument("text")
    goal = subs.add_parser("goal", help="Inspect or control a session goal")
    goal.add_argument("session", type=int)
    goal_actions = goal.add_subparsers(dest="goal_action", required=True)
    goal_actions.add_parser("get")
    goal_set = goal_actions.add_parser("set")
    goal_set.add_argument("objective")
    for action in ("pause", "resume", "clear"):
        goal_actions.add_parser(action)
    events = subs.add_parser("events")
    events.add_argument("session", type=int)
    events.add_argument("--last-event-id")
    answer = subs.add_parser("answer")
    answer.add_argument("session", type=int)
    answer.add_argument("run_id")
    answer.add_argument("interaction", type=int)
    answer.add_argument("answer_json", help='e.g. {"kind":"permission","decision":"deny"}')
    args = parser.parse_args()
    url = urllib.parse.urlsplit(args.url)
    if url.scheme not in ("http", "https") or not url.netloc or url.username or url.password or url.query or url.fragment:
        parser.error("URL must be an explicit http(s) address without credentials/query/fragment")
    token = args.token_file.read_text(encoding="utf-8").strip()
    if not token or any(c.isspace() for c in token):
        parser.error("Invalid bearer file")
    headers = {"Authorization": f"Bearer {token}"}
    path = "/sessions"
    payload = None
    if args.operation == "about":
        path = "/about"
    elif args.operation == "create":
        payload = {}
    elif args.operation != "list":
        path += f"/{args.session}"
        if args.operation not in ("get",):
            suffix = {"message": "messages", "answer": f"interactions/{getattr(args, 'interaction', 0)}/responses"}.get(args.operation, args.operation)
            path += f"/{suffix}"
        if args.operation in ("resume", "interrupt", "message", "answer"):
            payload = {}
        if args.operation == "goal" and args.goal_action != "get":
            payload = {"action": args.goal_action}
            if args.goal_action == "set":
                payload["objective"] = args.objective
        if args.operation == "interrupt" and args.run_id is not None:
            if not args.run_id.strip():
                parser.error("--run-id must not be blank")
            payload["run_id"] = args.run_id
        if args.operation == "message":
            payload["text"] = args.text
        if args.operation == "answer":
            payload.update(run_id=args.run_id, answer=json.loads(args.answer_json))
        if args.operation == "events" and args.last_event_id:
            headers["Last-Event-ID"] = args.last_event_id
    if payload is not None:
        if args.request_id == "":
            parser.error("--request-id must not be empty")
        payload["request_id"] = str(uuid.uuid4()) if args.request_id is None else args.request_id
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(args.url.rstrip("/") + path,
                                     data=None if payload is None else json.dumps(payload).encode("utf-8"),
                                     headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    try:
        with opener.open(request, timeout=35) as response:
            if response.headers.get("Bonsai-API-Version") != "experimental-v0":
                raise ValueError("Unexpected API version")
            if args.operation == "events":
                print_events(response)
                return
            result = json.load(response)
    except (OSError, http.client.HTTPException, ValueError, KeyboardInterrupt) as error:
        # A lost reply or server error can follow a committed mutation.
        rejected = isinstance(error, urllib.error.HTTPError) and error.code < 500
        if payload is not None and not rejected:
            retry = "the same --request-id"
            if args.request_id is None:
                retry = f"--request-id {payload['request_id']}"
            print("Mutation outcome unknown. Check current state before retrying.", file=sys.stderr)
            print(f"For an identical retry, use {retry}", file=sys.stderr)
        raise
    # A Windows pipe uses an old code page by default.
    sys.stdout.reconfigure(encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
    except http.client.HTTPException:
        print("Request failed: Incomplete or invalid HTTP response", file=sys.stderr)
        sys.exit(1)
    except urllib.error.HTTPError as error:
        with error:
            print(f"Request failed: {http_failure(error)}", file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, urllib.error.URLError) as error:
        print(f"Request failed: {error}", file=sys.stderr)
        sys.exit(1)
