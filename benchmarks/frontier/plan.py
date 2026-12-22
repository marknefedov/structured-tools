"""Render the complete schedule without starting an agent."""

import json
from hashlib import sha256
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = json.loads((HERE / "tasks.json").read_text())
TASKS = DATA["tasks"]
ORDER = (("B3", "B6", "B1", "B4", "B5", "B2"),
         ("B2", "B5", "B4", "B1", "B6", "B3"))
LISTING = "st (finds, reads, renames and type-checks code by symbol; see st --help)"
PROGRAMS = "bash, git, rg, python3, gcc, go, gofmt, gopls, pyright-langserver"


def prompt(task):
    return (
        task["request"] + "\n\n"
        "Make the change in this checkout. Keep the patch focused. "
        "Leave tests unchanged unless the task explicitly asks for a migration. "
        "Do not commit. Work offline using this checkout and installed programs. "
        "Run the relevant checks and briefly report the result.\n"
        "Suggested check: " + task["check"]
    )


def schedule():
    for arm in ("baseline", "optional"):
        programs = PROGRAMS + (", " + LISTING if arm == "optional" else "")
        for repeat, order in enumerate(ORDER, 1):
            assert sorted(order) == sorted(TASKS)
            for key in order:
                task = TASKS[key]
                message = prompt(task)
                yield dict(id=f"{arm}-{key}-{repeat}", task=key, arm=arm, repeat=repeat,
                           model="gpt-6.3-astra", effort="medium", seconds=600,
                           checkout=DATA["repositories"][task["repository"]],
                           prompt=message, prompt_sha256=sha256(message.encode()).hexdigest(),
                           inventory="Installed programs: " + programs)


if __name__ == "__main__":
    for row in schedule():
        print(json.dumps(row, sort_keys=True))
