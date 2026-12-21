"""Start the server: `python -m sipring`."""

import uvicorn

from .config import get_settings


def main() -> None:
    settings = get_settings()
    uvicorn.run("sipring.main:app", host=settings.host, port=settings.port)


if __name__ == "__main__":
    main()
