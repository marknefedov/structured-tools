"""Public behavior checks. Run externally with PYTHONPATH set to target src."""

from enum import Enum
from types import MappingProxyType

import click
import pytest
from click.testing import CliRunner


class Mode(Enum):
    HOT_FOOD = 17
    COLD = 19
    WARM = 20


def context(**kwargs):
    return click.Context(click.Command("dine"), **kwargs)


def modes():
    return click.Choice(
        iter(Mode), False, descriptions={Mode.WARM: "late", Mode.HOT_FOOD: "now"}
    )


def completions(param, ctx, prefix=""):
    return [(x.value, x.help) for x in param.shell_complete(ctx, prefix)]


def test_constructor_keyword_only():
    with pytest.raises(TypeError):
        click.Choice(["FOO"], False, {"FOO": "test"})


def test_keys_are_original_choices():
    with pytest.raises(ValueError):
        click.Choice(["Red"], False, descriptions={"red": "warm"})
    with pytest.raises(ValueError):
        click.Choice(Mode, descriptions={"COLD": "ice"})


def test_introspection_and_snapshots():
    mapping = {2: "two", 0: "zero"}
    tp = click.Choice(iter([0, 1, 2]), descriptions=MappingProxyType(mapping))
    mapping.clear()
    info = tp.to_info_dict()
    assert info == {
        "name": "choice",
        "param_type": "Choice",
        "choices": (0, 1, 2),
        "case_sensitive": True,
        "descriptions": {2: "two", 0: "zero"},
    }
    info["descriptions"].clear()
    assert tp.to_info_dict()["descriptions"] == {0: "zero", 2: "two"}
    assert tp.convert("0", None, None) == 0
    assert click.Option(["--n"], type=tp).get_help_record(context()) == (
        "--n [0|1|2]",
        "[0: zero; 2: two]",
    )


def test_option_help_order_and_context():
    tp = modes()
    opt = click.Option(
        ["--mode"],
        type=tp,
        required=True,
        help="Serving",
        envvar="DINE_MODE",
        show_envvar=True,
    )
    ctx = context(token_normalize_func=lambda v: v.replace("_", "-"))
    assert opt.get_help_record(ctx) == (
        "--mode [hot-food|cold|warm]",
        "Serving  [hot-food: now; warm: late]  [env var: DINE_MODE; required]",
    )
    assert opt.get_help_record(context()) == (
        "--mode [hot_food|cold|warm]",
        "Serving  [hot_food: now; warm: late]  [env var: DINE_MODE; required]",
    )
    assert opt.help == "Serving"


def test_argument_record_and_explicit_metavar():
    arg = click.Argument(["mode"], type=modes(), help="Choose", metavar="STYLE")
    assert arg.get_help_record(context()) == (
        "STYLE",
        "Choose  [hot_food: now; warm: late]",
    )
    assert click.Argument(["mode"], type=modes()).get_help_record(context()) == (
        "{hot_food|cold|warm}",
        "[hot_food: now; warm: late]",
    )


def test_descriptions_open_positional_section_without_other_help():
    @click.command()
    @click.argument("guest")
    @click.argument("mode", type=modes())
    def cli(guest, mode):
        click.echo(mode.name)

    result = CliRunner().invoke(cli, ["--help"], terminal_width=120)
    assert result.exit_code == 0, result.output
    section = result.output.split("Positional arguments:")[1].split("Options:")[0]
    assert section.count("GUEST") == 1
    assert "{hot_food|cold|warm}" in section
    assert result.output.count("[hot_food: now; warm: late]") == 1
    assert CliRunner().invoke(cli, ["Ada", "COLD"]).output == "COLD\n"


def test_suppression_keeps_completion():
    tp = click.Choice(["Red", "Blue"], False, descriptions={"Red": "warm"})
    assert (
        click.Option(["--secret"], type=tp, hidden=True).get_help_record(context())
        is None
    )
    opt = click.Option(
        ["--color"],
        type=tp,
        show_choices=False,
        help="Color",
        default="Blue",
        show_default=True,
    )
    assert opt.get_help_record(context()) == (
        "--color [TEXT]",
        "Color  [default: Blue]",
    )
    assert completions(opt, context()) == [("red", "warm"), ("blue", None)]


def test_completion_filtering_and_normalized_values():
    arg = click.Argument(["mode"], type=modes())
    ctx = context(token_normalize_func=lambda v: v.replace("_", "."))
    assert completions(arg, ctx) == [
        ("hot.food", "now"),
        ("cold", None),
        ("warm", "late"),
    ]
    assert completions(arg, ctx, "HOT.") == [("hot.food", "now")]
    assert completions(arg, ctx, "C") == [("cold", None)]
    assert completions(arg, ctx, "bogus") == []


def test_case_sensitive_and_subclass_normalization():
    class Dashed(click.Choice):
        def normalize_choice(self, choice, ctx):
            return super().normalize_choice(choice, ctx).replace("_", "-")

    tp = Dashed(["Db_Sync", "Run"], descriptions={"Db_Sync": "copy"})
    opt = click.Option(["--task"], type=tp)
    assert opt.get_help_record(context()) == ("--task [Db-Sync|Run]", "[Db-Sync: copy]")
    assert completions(opt, context(), "Db-") == [("Db-Sync", "copy")]
    assert completions(opt, context(), "db-") == []


def test_conversion_and_errors_unchanged():
    tp, baseline = modes(), click.Choice(Mode, False)
    ctx = context()
    param = click.Argument(["mode"], type=tp)
    assert tp.convert("WaRm", param, ctx) is Mode.WARM
    assert tp.convert(Mode.HOT_FOOD, param, ctx) is Mode.HOT_FOOD
    assert tp.get_missing_message(param, ctx) == baseline.get_missing_message(
        param, ctx
    )
    with pytest.raises(click.BadParameter) as err:
        tp.convert("bogus", param, ctx)
    assert err.value.message == baseline.get_invalid_choice_message("bogus", ctx)


@pytest.mark.parametrize("descriptions", [{}, None])
def test_empty_is_equivalent_to_unspecified(descriptions):
    tp = click.Choice(["a", "b"], descriptions=descriptions)
    arg = click.Argument(["mode"], type=tp)
    assert tp.to_info_dict() == click.Choice(["a", "b"]).to_info_dict()
    assert arg.get_help_record(context()) == ("{a|b}", "")
    assert completions(arg, context()) == [("a", None), ("b", None)]
    result = CliRunner().invoke(click.Command("go", params=[arg]), ["--help"])
    assert result.exit_code == 0
    assert "Positional arguments:" not in result.output
