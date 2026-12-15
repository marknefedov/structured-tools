import click


def parse(params, tokens, **settings):
    before = tokens.copy()
    ctx = click.Command('test', params=params).make_context('test', tokens, **settings)
    assert before == tokens
    assert not ctx.args
    return ctx.params


def tail():
    return [click.Argument(['sources'], nargs=-1), click.Argument(['target'], nargs=2)]


for width in (2, 3, 4, 7):
    option = click.Option(['-t', '--triple'], multiple=True, nargs=width)
    v = click.Option(['-v'], count=True)
    words = ['A', '-1', '', '--', 'Q', 'W', '-v'][:width]
    more = [str(x) for x in range(width)]
    tokens = ['--triple=A', *words[1:], 'a', '-vvt0', *more[1:], 'b', '--', '-z', 'dst', 'out']
    assert parse([v, option, *tail()], tokens) == dict(v=2, triple=(tuple(words), tuple(more)),
                                                      sources=('a','b','-z'), target=('dst','out'))
    try:
        parse([option], ['-t', *words[:-1]])
    except click.BadOptionUsage:
        pass
    else:
        raise AssertionError('missing option value accepted')

assert parse([click.Option(['--a'], type=int, nargs=4)], ['--a=1', '-2','0','9']) == {'a':(1,-2,0,9)}
assert parse([click.Option(['-v'], count=True), click.Argument(['items'], nargs=-1)],
             ['-zvavzb', '--foo=3','--','--x','a','--','-v'], ignore_unknown_options=True) == {
                 'v':2, 'items':('-zazb','--foo=3','--x','a','--','-v')}
assert parse([click.Option(['-v'], count=True),click.Argument(['items'], nargs=-1)],
             ['-v', 'A', '-v','B','--','C'], allow_interspersed_args=False) == {
                 'v':1, 'items':('A','-v','B','--','C')}

def trailing():
    return [click.Argument(['front']), click.Argument(['mid'], nargs=-1),
            click.Argument(['opt'], required=False, default='unset'),
            click.Argument(['trio'], nargs=3), click.Argument(['end'], nargs=2)]


for n in (0, 1, 2, 9):
    mid = [str(i) for i in range(n)]
    assert parse(trailing(), ['0', *mid, 'a', 'b', 'c', 'd', 'e','f']) == {
        'front':'0','mid':tuple(mid),'opt':'a','trio':('b','c','d'),'end':('e','f')}
assert parse(trailing(), ['0','b','c','d','e','f']) == {
    'front':'0','mid':(),'opt':'unset','trio':('b','c','d'),'end':('e','f')}
