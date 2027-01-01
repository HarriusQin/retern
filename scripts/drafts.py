"""Disposable, unsubmitted Codex and Claude Code draft workloads."""

import time

COMMANDS = {
    "claude": "claude --bare",
    "codex": """codex -c check_for_update_on_startup=false -c 'model_provider="lab"' -c 'model_providers.lab={name="local-test",base_url="http://127.0.0.1:1/v1",wire_api="responses",requires_openai_auth=false}'""",
}

SETUP = """set -eu
export PATH="$HOME/.local/bin:/opt/homebrew/bin:$PATH"
work=$(mktemp -d)
cd "$work"
mkdir empty
cd empty
export DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
export CODEX_HOME="$work/codex"
export CLAUDE_CONFIG_DIR="$work/claude"
mkdir "$CODEX_HOME" "$CLAUDE_CONFIG_DIR"
printf '%s' '{"theme":"dark","hasCompletedOnboarding":true}' > "$CLAUDE_CONFIG_DIR/.claude.json"
printf '[projects."%s"]\\ntrust_level = "trusted"\\n' "$(pwd -P)" > "$CODEX_HOME/config.toml"
trap 'cd / && rm -rf -- "$work"' EXIT
"""


def ready(app, wait_for, send):
    if app == "codex":
        wait_for(lambda s: "›" in s and "shortcuts" in s and "loading" not in s)
    else:

        def menu(s):
            return "Try the new fullscreen" in s or (
                "❯" in s
                and (
                    "shortcuts" in s.lower()
                    or "shift+tab" in s.lower()
                    or ("\n❯\n" in s and "Claude" in s)
                )
            )

        first = wait_for(
            lambda s: (
                menu(s)
                or (
                    "Accessing workspace" in s
                    and "Quick safety check" in s
                    and "/empty" in s
                    and ("❯ No, exit" in s or "❯ Yes, I trust this folder" in s)
                )
            )
        )
        if "Accessing workspace" in first:
            # Only the new empty directory with disposable config.
            time.sleep(1.1)
            if "❯ No, exit" in first:
                send(b"\x1b[B")
                wait_for(lambda s: "❯ Yes, I trust this folder" in s and "/empty" in s)
            send(b"\r")
            first = wait_for(menu)
        if "Try the new fullscreen" in first:
            send(b"\x1b")
            wait_for(
                lambda s: (
                    "❯" in s
                    and (
                        "shortcuts" in s.lower()
                        or "shift+tab" in s.lower()
                        or ("\n❯\n" in s and "Claude" in s)
                    )
                )
            )
