"""Starts mlx-audio's server so that it only answers programs on this Mac.

The server has no authentication, so this refuses requests made by web pages
from any other site, and requests addressed to anything but this machine.
Yarvis runs it in the environment `uvx` builds for mlx-audio. By hand, run it
from the repo with `uv run python`; see docs/voice-server.md. It takes the same
arguments as `mlx_audio.server`, except `--reload`. The Studio UI
(`--start-ui`) is a page from another origin, so it can't call this server.
"""

import re
import sys

LOOPBACK_HOST = re.compile(r"(127\.0\.0\.1|localhost|\[::1\])(:\d+)?", re.IGNORECASE)


def is_local_request(headers: list[tuple[bytes, bytes]]) -> bool:
    """Whether a request comes from a program on this Mac or the server's own pages.

    `headers` are ASGI's: lowercase names, one entry per header line.
    """

    def values(name: bytes) -> list[str]:
        return [value.decode("latin-1") for key, value in headers if key == name]

    hosts = values(b"host")
    if len(hosts) != 1 or not LOOPBACK_HOST.fullmatch(hosts[0]):
        return False
    own_origin = f"http://{hosts[0]}".lower()
    if any(origin.lower() != own_origin for origin in values(b"origin")):
        return False
    # The browser's own account of where a request came from. "none" is an address
    # the user typed.
    return all(site in ("same-origin", "none") for site in values(b"sec-fetch-site"))


class LocalRequestsOnly:
    """ASGI middleware that refuses HTTP and websocket requests that aren't local."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] == "lifespan" or is_local_request(scope["headers"]):
            await self.app(scope, receive, send)
        elif scope["type"] == "websocket":
            # Closing before accepting makes the server answer the handshake with 403.
            await receive()
            await send({"type": "websocket.close", "code": 1008})
        else:
            await send(
                {
                    "type": "http.response.start",
                    "status": 403,
                    "headers": [(b"content-type", b"text/plain; charset=utf-8")],
                }
            )
            await send({"type": "http.response.body", "body": b"Only local requests are allowed.\n"})


def main() -> None:
    # The reloader serves the app from a child process, which wouldn't have the
    # middleware. argparse also accepts shortened flags, and `--rel` is the
    # shortest that isn't ambiguous with `--realtime`.
    if any(arg.startswith("--rel") for arg in sys.argv[1:]):
        sys.exit("--reload is not supported here")

    from mlx_audio import server

    # main() puts its CORS middleware outside this one, so CORS answers preflights
    # itself. The requests that follow them still get checked.
    server.app.add_middleware(LocalRequestsOnly)
    server.main()


if __name__ == "__main__":
    main()
