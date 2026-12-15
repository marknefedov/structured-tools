"""Private Click behavior probes. Only the local checkout and stdlib are needed."""

import contextlib
import io
import os
import sys
from pathlib import Path
from unittest.mock import patch

source = Path(sys.argv[1]).resolve() / "src"
sys.path.insert(0, str(source))

import click
from click.shell_completion import ShellComplete
from click.testing import CliRunner

if Path(click.__file__).resolve().parent != source / "click":
    raise RuntimeError("expected checkout source")


def aliases():
    @click.command()
    @click.option("-c", "--paint-code", "--color")
    def cli(paint_code):
        return paint_code

    result = CliRunner().invoke(cli, ["--color", "blue"], standalone_mode=False)
    return result.return_value, "blue"


def repeated():
    events = []

    def record(ctx, param, value):
        events.append((param.name, value))
        return value

    @click.command()
    @click.option("--mode", callback=record)
    @click.option("--tag", multiple=True, callback=record)
    def cli(mode, tag):
        pass

    args = ["--tag", "one", "--mode", "fast", "--tag", "two"]
    result = CliRunner().invoke(cli, args)
    if result.exception:
        raise result.exception
    return events, [("tag", ("one", "two")), ("mode", "fast")]


def borrowed():
    stream = io.StringIO()
    with contextlib.redirect_stdout(stream), click.Context(click.Command("out")) as ctx:
        wrapped = click.File("w", lazy=True).convert("-", None, ctx)
        wrapped.write("hello")
    return stream.closed, False


def prefix():
    arg = click.Option(["---label"])
    return arg.name, "_label"


def choice():
    def normalize(token):
        return "New York" if token == "NY" else token

    @click.command(context_settings={"token_normalize_func": normalize})
    @click.argument("city", type=click.Choice(["New York"], case_sensitive=False))
    def cli(city):
        return city

    result = CliRunner().invoke(cli, ["NY"], standalone_mode=False)
    if result.exception and not isinstance(result.exception, click.BadParameter):
        raise result.exception
    return result.return_value, "New York"


def complete():
    arg = click.Argument(
        ["theme"], envvar="THEME", type=click.Choice(["night", "light"])
    )
    command = click.Command("demo", params=[arg])
    comp = ShellComplete(command, {}, "demo", "_DEMO_COMPLETE")
    with patch.dict(os.environ, THEME="night"):
        return [s.value for s in comp.get_completions([], "l")], ["light"]


def collection():
    def group(*names):
        return click.Group(commands=[click.Command(name) for name in names])

    cli = click.CommandCollection(
        sources=[group("push", "pull"), group("add", "pull")],
        commands=[click.Command("local")],
    )
    return cli.list_commands(click.Context(cli)), ["add", "local", "pull", "push"]


def teardown():
    seen = []
    with (
        click.Context(click.Command("outer")) as parent,
        click.Context(click.Command("inner"), parent=parent) as child,
    ):
        child.call_on_close(
            lambda: seen.append(click.get_current_context().command.name)
        )
    return seen, ["inner"]


def short_help():
    cmd = click.Command("push", help="Save   the\nwork\n\nMore details.")
    return cmd.get_short_help_str(), "Save the work"


def paths():
    @click.command()
    @click.option("--path", type=click.Path(), multiple=True, envvar="PATHS")
    def cli(path):
        return path

    names = (" first", "last ")
    result = CliRunner().invoke(
        cli, [], env={"PATHS": os.pathsep.join(names)}, standalone_mode=False
    )
    if result.exception:
        raise result.exception
    return result.return_value, names


probes = [
    aliases,
    repeated,
    borrowed,
    prefix,
    choice,
    complete,
    collection,
    teardown,
    short_help,
    paths,
]
number = int(sys.argv[2])
if not 1 <= number <= len(probes):
    raise ValueError("case out of range")
actual, expected = probes[number - 1]()
if actual != expected:
    print(f"case {number} expected {expected!r}, got {actual!r}", file=sys.stderr)
    sys.exit(42)
