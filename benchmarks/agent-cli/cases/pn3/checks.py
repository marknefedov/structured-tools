import ast
import asyncio
import inspect
from pathlib import Path
import httpx
from httpx._client import BaseClient, ClientState, USE_CLIENT_DEFAULT

tree=ast.parse(Path('httpx/_client.py').read_text())
classes={node.name:node for node in tree.body if isinstance(node,ast.ClassDef)}
helper=BaseClient.__dict__['_prepare_send']
assert not inspect.iscoroutinefunction(helper)
sig=inspect.signature(helper)
assert list(sig.parameters)==['self','request','auth','follow_redirects']
assert sig.return_annotation is not inspect.Signature.empty
assert all(p.annotation is not inspect.Signature.empty for p in list(sig.parameters.values())[1:])


def attrs(node):
    return [n.attr for n in ast.walk(node) if isinstance(n,ast.Attribute)]


for cls in (httpx.Client,httpx.AsyncClient):
    assert cls._prepare_send is helper
    send, = (n for n in classes[cls.__name__].body if getattr(n,'name',None)=='send')
    fields=attrs(send)
    assert fields.count('_prepare_send')==1
    assert not {'_state','is_closed','_build_request_auth','_set_timeout','follow_redirects'} & set(fields)
    assert inspect.iscoroutinefunction(cls.send) == (cls is httpx.AsyncClient)
    params=inspect.signature(cls.send).parameters
    assert list(params)==['self','request','stream','auth','follow_redirects']
    assert params['stream'].default is False
    for name in ['auth','follow_redirects']:
        assert params[name].default is USE_CLIENT_DEFAULT
        assert params[name].kind is inspect.Parameter.KEYWORD_ONLY


def req():
    return httpx.Request('GET','https://fixture.test/')


def exercise(cls):
    auth=httpx.Auth()
    c=cls(transport=httpx.MockTransport(lambda r: httpx.Response(200)),auth=auth, follow_redirects=True,timeout=8)
    steps=[]
    timeout=c._set_timeout
    def before(request):
        assert c._state is ClientState.OPENED
        steps.append('timeout')
        timeout(request)
    c._set_timeout=before
    build=c._build_request_auth
    def after(request,auth):
        assert 'timeout' in request.extensions
        steps.append('auth')
        return build(request,auth)
    c._build_request_auth=after
    request=req()
    assert c._prepare_send(request, USE_CLIENT_DEFAULT, USE_CLIENT_DEFAULT)==(auth,True)
    assert request.extensions['timeout']==httpx.Timeout(8).as_dict()
    assert steps==['timeout','auth']
    request.extensions['timeout']={'read':9}
    other=httpx.Auth()
    assert c._prepare_send(request,other,False)==(other,False)
    assert request.extensions['timeout']=={'read':9}
    disabled,flag=c._prepare_send(request,None,True)
    assert isinstance(disabled,httpx.Auth) and disabled is not auth and flag is True
    c._state=ClientState.CLOSED
    steps.clear()
    try:
        c._prepare_send(req(),None,False)
    except RuntimeError as err:
        assert 'closed' in str(err)
    else:
        raise AssertionError('sent through a closed client')
    assert not steps and c.is_closed


class Broken(httpx.SyncByteStream,httpx.AsyncByteStream):
    def __init__(self):
        self.closes=0
    def __iter__(self):
        yield b'hello'
        raise ValueError('bad stream')
    async def __aiter__(self):
        for chunk in self:
            yield chunk
    def close(self):
        self.closes+=1
    async def aclose(self):
        self.closes+=1


async def run(cls):
    exercise(cls)
    calls=[]
    def handler(request):
        calls.append((request.url.path,request.headers.get('authorization')))
        if request.url.path=='/':
            return httpx.Response(302,headers={'Location':'/target'})
        return httpx.Response(200,stream=body)
    c=cls(transport=httpx.MockTransport(handler), follow_redirects=False)
    first=[]
    def intercept(request, auth, follow_redirects):
        first.append((request,auth,follow_redirects))
        return httpx.BasicAuth('a','b'),True
    c._prepare_send=intercept
    for stream in (False,True):
        body=Broken()
        first.clear()
        calls.clear()
        request=req()
        try:
            response=c.send(request,stream=stream,auth=None,follow_redirects=False)
            if cls is httpx.AsyncClient:
                response=await response
        except ValueError as exc:
            assert not stream and str(exc)=='bad stream' and body.closes==1
        else:
            assert stream and not body.closes and response.status_code==200
            assert len(response.history)==1
            if cls is httpx.AsyncClient:
                await response.aclose()
            else:
                response.close()
            assert body.closes==1
        assert calls==[('/','Basic YTpi'),('/target','Basic YTpi')]
        assert first==[(request,None,False)]


for cls in (httpx.Client,httpx.AsyncClient):
    asyncio.run(run(cls))
