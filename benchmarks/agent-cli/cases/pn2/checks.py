import click
from click.exceptions import NoSuchCommand


def lookup(group, word, **kw):
    ctx = click.Context(group, **kw)
    return group.resolve_command(ctx, [word,'x','--foo'])


def missing(group, word):
    try:
        lookup(group,word)
    except click.NoSuchOption:
        assert word.startswith('-')
        return
    except NoSuchCommand:
        return
    raise AssertionError(f'accepted {word!r}')


def ambiguous(group,word,names,**kw):
    try:
        lookup(group,word,**kw)
    except click.UsageError as error:
        msg = str(error)
        assert 'Ambiguous' in msg and 'deploy-hidden' not in msg and 'phantom' not in msg
        assert all(w in msg for w in names)
        assert [msg.index(w) for w in names]==sorted(msg.index(w) for w in names)
    else:
        raise AssertionError('missing ambiguous command error')


def command(name):
    return click.Command(name, callback=lambda: name)


left = command('deployment')
right = command('deploy')
hidden = click.Command('deploy-hidden',hidden=True)
exact = click.Group('g', commands=[left,right,hidden])
assert exact.allow_abbrev is False
assert exact.to_info_dict(click.Context(exact))['allow_abbrev'] is False
missing(exact,'de')
g = click.Group('g',commands=[left,right,hidden], allow_abbrev=True)
assert g.allow_abbrev is True and g.to_info_dict(click.Context(g))['allow_abbrev'] is True
assert lookup(g,'deploy')==(right.name,right,['x','--foo'])
assert lookup(g,'DEPLOY',token_normalize_func=str.lower)[1] is right
assert lookup(g,'deploy-hidden')[1] is hidden
assert lookup(g,'DEPLOYM', token_normalize_func=str.lower)==(left.name,left,['x','--foo'])
missing(g,'deploy-h')
missing(g,'unknown')
assert lookup(g,'dep',resilient_parsing=True)==(None,None,['x','--foo'])
assert lookup(g,'unknown',resilient_parsing=True)==(None,None,['x','--foo'])
assert g.get_command(click.Context(g),'deploym') is None
g.add_command(command('DEPLOY'))
assert lookup(g,'DEPLOY',token_normalize_func=str.lower)[0]=='DEPLOY'

class Lazy(click.Group):
    def list_commands(self,ctx):
        return ['deploy-hidden','dent','dep-phantom','delta','dent']
    def get_command(self,ctx,cmd_name):
        return {'deploy-hidden':hidden,'dent':left,'delta':right}.get(cmd_name)

lazy = Lazy('g',allow_abbrev=True)
assert lookup(lazy,'den')==('dent',left,['x','--foo'])
ambiguous(lazy, 'DE',['delta','dent'],token_normalize_func=str.lower)
collection = click.CommandCollection(name='mix',sources=[lazy,g],allow_abbrev=True)
assert lookup(collection,'den')[0]=='dent'
assert lookup(collection,'deploym')[0]=='deployment'
single = click.Group('g',allow_abbrev=True,commands={'foo':left})
missing(single,'')
single.add_command(left,'--optional')
missing(single,'--opt')
single.add_command(left,'foo-alias')
assert lookup(single,'fo',resilient_parsing=True)[1] is None
alt = click.Group('g',allow_abbrev=True,commands={'zoom':left,'zebra':left})
ambiguous(alt,'z',['zebra','zoom'])
assert alt.list_commands(click.Context(alt))==['zebra','zoom']

seen=[]
@click.group(allow_abbrev=True)
@click.pass_context
def cli(ctx):
    seen.append(ctx.invoked_subcommand)

@click.command('impl')
@click.option('--count',type=int)
@click.pass_context
def impl(ctx,count):
    return ctx.info_name,count

cli.add_command(impl,'release')
assert cli.main(args=['rel'],standalone_mode=False,default_map={'release':{'count':12}})==('release',12)
assert seen==['release']
chain=click.Group('g',chain=True,allow_abbrev=True,commands=[command('first'),command('second')])
assert chain.main(args=['fi','sec'],standalone_mode=False)==['first','second']
