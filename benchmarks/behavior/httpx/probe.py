"""Public HTTPX behavior probes. No request leaves the in-process transport."""

import gzip
import io
import sys
from pathlib import Path

import httpx

if Path(httpx.__file__).resolve().parent != Path.cwd() / "httpx":
    raise RuntimeError("expected HTTPX to be imported from the checkout")


def check(actual, expected):
    if actual != expected:
        print(f"Expected {expected!r}, got {actual!r}", file=sys.stderr)
        raise SystemExit(42)


def client(**kwargs):
    def handle(request):
        if request.url.path == "/start":
            return httpx.Response(302, headers={"Location": "/end"})
        return httpx.Response(200)

    return httpx.Client(
        transport=httpx.MockTransport(handle),
        base_url="https://example.test/",
        trust_env=False,
        **kwargs,
    )


def header_ownership():
    with client(headers={"X-Tone": "blue"}) as c:
        first = c.build_request("POST", "/")
        first.headers["X-Tone"] = "red"
        second = c.build_request("GET", "/")
        check(c.headers["X-Tone"], "blue")
        check(second.headers["X-Tone"], "blue")
        check("Content-Length" in c.headers, False)


def history():
    class TwoRequests(httpx.Auth):
        def auth_flow(self, request):
            first = yield request
            yield first.next_request

    with client(auth=TwoRequests()) as c:
        final = c.get("/start", follow_redirects=False)
        check(final.status_code, 200)
        check([r.status_code for r in final.history], [302])


def split_stream():
    response = httpx.Response(200, content=iter([b"a", b"bcd"]))
    check(list(response.iter_bytes(3)), [b"abc", b"d"])


def append_param():
    before = httpx.QueryParams("a=1&a=2&b=3")
    after = before.add("a", False)
    check(str(before), "a=1&a=2&b=3")
    check(str(after), "a=1&a=2&a=false&b=3")
    check(str(after.add("c", None)), "a=1&a=2&a=false&b=3&c=")


def empty_params():
    with client() as c:
        check(c.get("/?page=2").url.query, b"page=2")
        check(c.get("/?page=2", params={}).url.query, b"")


def layered_encoding():
    raw = gzip.compress(gzip.compress(b"layers", mtime=0), mtime=0)
    response = httpx.Response(
        200, content=raw, headers={"Content-Encoding": "gzip, gzip"}
    )
    check(response.content, b"layers")


def multipart_size():
    class Unknown:
        def read(self, size):
            return b""

    with client() as c:
        req = c.build_request(
            "POST",
            "/",
            data={"name": ["café", "bar"]},
            files={"image": ("logo.svg", io.BytesIO(b"payload"))},
        )
        check(int(req.headers["Content-Length"]), len(req.read()))
        unknown = c.build_request("POST", "/", files={"image": ("logo.svg", Unknown())})
        check(unknown.headers["Transfer-Encoding"], "chunked")


def repeated_extensions():
    extensions = {"label": "example"}
    with client() as c:
        first = c.build_request("GET", "/", extensions=extensions, timeout=1)
        second = c.build_request("GET", "/", extensions=extensions, timeout=3)
    check(first.extensions["timeout"]["read"], 1)
    check(second.extensions["timeout"]["read"], 3)
    check(extensions, {"label": "example"})


def split_headers():
    headers = httpx.Headers([("X-Tag", " a, b "), ("x-tag", "c,,")])
    check(headers.get_list("x-TAG"), [" a, b ", "c,,"])
    check(headers.get_list("x-TAG", split_commas=True), ["a", "b", "c", "", ""])
    check(headers.get_list("other", split_commas=True), [])


def empty_query():
    with client() as c:
        check(c.get("/item").url.raw_path, b"/item")
        check(c.get("/item?").url.raw_path, b"/item?")


if __name__ == "__main__":
    probes = (
        header_ownership,
        history,
        split_stream,
        append_param,
        empty_params,
        layered_encoding,
        multipart_size,
        repeated_extensions,
        split_headers,
        empty_query,
    )
    index = int(sys.argv[1])
    if not 1 <= index <= len(probes):
        raise SystemExit(2)
    probes[index - 1]()
