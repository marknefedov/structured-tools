import io
import asyncio
import httpx
from httpx._utils import peek_filelike_length

class Traced(io.BytesIO):
    def __init__(self, value):
        super().__init__(value)
        self.reads = []

    def read(self, size=-1):
        assert 0 < size <= 65536
        self.reads.append(size)
        return super().read(size)


class OnePass:
    def __init__(self):
        self.items = iter([b'abc', b'def', b''])
        self.reads = 0

    def read(self, n):
        assert 0 < n <= 65536
        self.reads += 1
        return next(self.items)

    def seek(self, *args):
        raise io.UnsupportedOperation


async def consume(s):
    return b''.join([chunk async for chunk in s])


def build(files):
    return httpx.Request('POST','https://example.test/',data={'name':['a','b']},files=files,
                         headers={'Content-Type':'multipart/form-data; boundary="mB99"'})


def framing(req, body):
    assert 'Transfer-Encoding' not in req.headers
    assert int(req.headers['Content-Length'])==len(body)
    assert body.startswith(b'--mB99\r\n') and body.endswith(b'--mB99--\r\n')


data = b'abcd'*33000
file = Traced(data)
file.seek(211)
assert peek_filelike_length(file)==len(data)
assert file.tell()==211 and not file.reads
req = build({'asset': ('test.bin',file)})
assert not file.reads and file.tell()==211
for body in (b''.join(req.stream), asyncio.run(consume(req.stream)), b''.join(req.stream)):
    framing(req,body)
    assert body.count(data)==1
assert not file.closed

req=build([('asset',('one.txt','café😅')), ('side',('two.bin',b'abc\x00')),
           ('asset',('three.sql',b'xyz','text/sql',{'cONTENT-type':'custom/type'}))])
body=req.read()
framing(req,body)
assert body.count(b'name="name"')==2 and body.index(b'\r\na\r\n')<body.index(b'\r\nb\r\n')
assert body.count(b'name="asset"')==2
assert body.index('café😅'.encode())<body.index(b'abc\x00')<body.index(b'xyz')
assert b'custom/type' in body and b'text/sql' not in body
req=build({'code': ('a.txt','\u2603')})
framing(req,req.read())
unknown = OnePass()
req=build({'raw': ('a.bin',unknown)})
assert not unknown.reads
assert req.headers['Transfer-Encoding']=='chunked' and 'Content-Length' not in req.headers
assert b'abcdef' in asyncio.run(consume(req.stream))
assert unknown.reads==3
