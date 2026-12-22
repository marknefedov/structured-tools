"""Expected syntax tree for a strictly mechanical API migration."""
import ast


def migration(tree):
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.name == "get_compiler":
            args = node.args
            args.kwonlyargs = args.args[1:]
            args.args = args.args[:1]
            args.kw_defaults = args.defaults
            args.defaults = []
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                and node.func.attr == "get_compiler"):
            names = ("using", "connection", "elide_empty")
            node.keywords[:0] = [ast.keyword(arg=names[i], value=value)
                                 for i, value in enumerate(node.args)]
            node.args = []
    return tree
