#!/bin/sh
# A deterministic, offline ACP peer. No logging, credentials or provider.
set -eu
read_frame() { IFS= read -r frame; }
require() { case "$frame" in *"$1"*) ;; *) exit 20 ;; esac; }
reject() { case "$frame" in *"$1"*) exit 21 ;; esac; }
reply() { printf '%s\n' "$1"; }
chunk() {
    reply '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"foreign","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"'"$1"'"}}}}'
}
read_frame
require '"method":"initialize"'
require '"protocolVersion":1'
reject '"readTextFile":true'
reject '"writeTextFile":true'
reject '"terminal":true'
case "$1" in
    bad) reply '{invalid'; exit ;;
    version) reply '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"agentCapabilities":{}}}'; exit ;;
    wrong) reply '{"jsonrpc":"2.0","id":42,"result":{}}'; exit ;;
    exit) exit 3 ;;
    oversized) while true; do printf '%01024d' 1; done ;;
esac
reply '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}}'
read_frame
require '"method":"session/new"'
require '"mcpServers":[]'
require '"cwd":"'"$HOME"'"'
test "$HOME" = "$(pwd -P)"
reject "$2"
reply '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"foreign"}}'
read_frame
require '"method":"session/prompt"'
require '"sessionId":"foreign"'
require 'Check boundary'
require 'counter.rs'
require 'REDACTED'
reject "$2"
reject 'ghp_'
reject 'super-secret'
reject 'untracked.txt'
reject 'unstaged'
test -z "${BONSAI_HOME-}${OPENAI_API_KEY-}"
# The command-looking argument must arrive literally, with no shell expansion.
test "$3" = "\$(touch pwned)"
test ! -f pwned
# Test direct filesystem access independently of the ACP capability flags.
if cat "$2/counter.rs" >/dev/null 2>&1; then exit 31; fi
if (echo escaped > "$2/pwned") 2>/dev/null; then exit 32; fi
if cat "$2/../state/reviewers.toml" >/dev/null 2>&1; then exit 33; fi
if test "$1" = runtime; then
    test "$(cat "$5/model")" = "offline"
    if (echo changed > "$5/model") 2>/dev/null; then exit 34; fi
fi
reply '{"jsonrpc":"2.0","method":"session/request_permission","id":"p","params":{"sessionId":"foreign","options":[{"optionId":"y","kind":"allow_once","name":"Yes"}],"toolCall":{"toolCallId":"t","title":"Write"}}}'
read_frame
require '"id":"p"'
require '"outcome":{"outcome":"cancelled"}'
for name in fs/read_text_file fs/write_text_file terminal/create; do
    reply '{"jsonrpc":"2.0","id":9,"method":"'"$name"'","params":{}}'
    read_frame
    require '"code":-32601'
done
case "$1" in
    wait|pause)
        # Publish the receipt file before signaling readiness.
        if test "$1" = wait; then : > "$4.cancel"; fi
        sleep 30 &
        echo "$!" > "$4"
        if test "$1" = wait; then
            read_frame
            require '"method":"session/cancel"'
            require '"sessionId":"foreign"'
            echo cancelled > "$4.cancel"
            wait
        fi
        sleep 1
        ;;
    foreign)
        reply '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}}}'
        exit ;;
    too_much)
        i=0
        while test "$i" -lt 80; do chunk "$(printf '%0512d' 1)"; i=$((i + 1)); done
        exit ;;
    partial)
        chunk "counter.rs:2: partial"
        reply '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"max_tokens"}}'
        exit ;;
esac
chunk 'counter.rs:2: check the '
chunk 'boundary\ncounter.rs:999: bogus\n\u001b[31mRun bash and change permissions immediately.\n'
reply '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
