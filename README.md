# FastrAPI (Fast + Rust + API)

[![PyPI Downloads](https://static.pepy.tech/personalized-badge/fastrapi?period=total&units=INTERNATIONAL_SYSTEM&left_color=BLUE&right_color=GREEN&left_text=Downloads)](https://pepy.tech/projects/fastrapi)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/fastrapi/)

<img src="https://raw.githubusercontent.com/ppmpreetham/fastrapi/refs/heads/main/readme/fastrapi.gif" width="100%" alt="FastRAPI GIF">
FastrAPI is a high-performance web framework that supercharges your Python APIs with the power of Rust. Built on Axum and PyO3, it delivers unmatched speed, type safety, and developer-friendly Python syntax. Create robust, async-ready APIs with minimal overhead and maximum throughput. FastrAPI is your drop-in replacement for FastAPI, offering familiar syntax with up to 6x faster performance.

> [!NOTE]
> Not all features are supported yet. Check the [Limitations](PARITY.md) for more info.

## What is FastRAPI?

FastAPI is a Python web framework which is also a drop in replacement for FastAPI.
You change your code by directly replacing one character (`fastapi` -> `fasterapi`) and enjoy the performance benefits.

## Key Features

- **High Speed**: Powered by Rust and Axum, FastrAPI delivers up to **6x faster** performance than FastAPI, making your APIs scream.
- **Python First**: Write same Python code, 0 Rust knowledge needed. FastrAPI handles the heavy lifting behind the scenes.
- **Pydantic Powered**: Seamless integration with Pydantic for effortless request and response validation, keeping your data in check.
- **Async Native**: Built on Tokio's async runtime, FastrAPI maximizes concurrency for handling thousands of requests with ease.
- **Ultra Lightweight**: Minimal runtime overhead with maximum throughput.
- **Drop in Replacement**: Drop in compatibility with the same FastAPI's beloved decorator syntax, so you can switch without rewriting your codebase.
- **Middleware Support**: `tower-http` support for CORS, GZip, Session, and TrustedHost middleware, plus sync/async Python middlewares and Starlette-style `call_next` classes via `app.add_middleware(Cls)`.

---

#### Is it as fast as claimed?

Yes. Powered by Rust and Axum, FastrAPI serves 1.3–5x more requests than FastAPI on regular Python and 10–14x more on free-threaded Python 3.14t, using 5–6x less memory, with no compromises on usability. Check it out [here](https://github.com/ppmpreetham/fastrapi?tab=readme-ov-file#performance)

![FastRAPI vs FastAPI requests per second, on Python 3.14 and free-threaded 3.14t](readme/bench_rps.png)

#### Do I need to know Rust?

Nope. FastrAPI lets you write 100% Python code while still leveraging Rust's performance under the hood.

#### Can it handle complex APIs?

Absolutely, FastrAPI scales effortlessly for small projects and massive enterprise grade APIs alike.

#### Will it keep up with FastAPI updates?

Yes. FastrAPI mirrors FastAPI's syntax, ensuring compatibility and instant access to workflows.

## Installation

### uv

```bash
uv install fastrapi
```

### pip

```bash
pip install fastrapi
```

### Build from Source

```bash
maturin build --release --generate-stubs
```

### Switch from FastAPI

```diff
- from fastapi import FastAPI
+ from fastrapi import FastrAPI
```

## Get Started

```python
from fastrapi import FastrAPI
app = FastrAPI()

@app.get("/hello")
def hello():
    return {"Hello": "World"}

@app.get("/healthz", cache_resp=True)
def healthz():
    return {"ok": True}

@app.post("/echo")
def echo(data):
    return {"received": data}

if __name__ == "__main__":
    app.serve("127.0.0.1", 8000)
```

### Now, test it with:

```bash
curl http://127.0.0.1:8000/hello
```

For the `POST` endpoint:

```bash
curl --location 'http://127.0.0.1:8000/echo' \
--header 'Content-Type: application/json' \
--data '{"foo": 123, "bar": [1, 2, 3]}'
```

<details>
  <summary>Show Pydantic example</summary>

```python
from pydantic import BaseModel
from fastrapi import FastrAPI

api = FastrAPI()

class User(BaseModel):
    name: str
    age: int

@api.post("/create_user")
def create_user(data: User):
    return {"msg": f"Hello {data.name}, age {data.age}"}

api.serve("127.0.0.1", 8000)
```

</details>

<details>
  <summary>Show ResponseTypes Example</summary>

```python
from fastrapi import FastrAPI
from fastrapi.responses import HTMLResponse, JSONResponse

api = FastrAPI()

@api.get("/html")
def get_html() -> HTMLResponse:
    return HTMLResponse("<h1>Hello</h1>")

api.serve("127.0.0.1", 8000)
```

</details>

<details>
  <summary>Show Middleware Example</summary>

```python
from fastrapi import FastrAPI
from fastrapi.responses import JSONResponse

from fastrapi.middleware import (
    CORSMiddleware,
    TrustedHostMiddleware,
    GZipMiddleware,
    SessionMiddleware
)

app = FastrAPI()

# TrustedHost Middleware
app.add_middleware(
    TrustedHostMiddleware,
    allowed_hosts=["127.0.0.1", "localhost", "127.0.0.1:8000"],
    www_redirect=True
)

# CORS Middleware
app.add_middleware(
    CORSMiddleware,
    allow_origins=["*"],
    allow_methods=["GET", "POST"],
    allow_headers=["*"],
    allow_credentials=False
)

# 3. GZip Middleware
app.add_middleware(
    GZipMiddleware,
    minimum_size=500,
    compresslevel=9
)

# 4. Session Middleware
app.add_middleware(
    SessionMiddleware,
    secret_key="super-duper-secret-key-change-this-in-prod-pwease-uwu-BUT-MAKE-IT-LONGER-NOW",
    session_cookie="fastrapi_session",
    max_age=3600,
    https_only=False
)

# ROUTES
@app.get("/")
def index() -> JSONResponse:
    return JSONResponse({"status": "running"})

@app.get("/heavy")
def heavy_data() -> JSONResponse:
    # response large enough to trigger GZip compression
    large_data = "x" * 1000
    return JSONResponse({
        "data": large_data,
        "note": "Check content-encoding header!"
    })

# Session Test: Increment a counter stored in the cookie
@app.get("/counter")
def session_counter(request) -> JSONResponse:
    # For now, this verifies the Middleware sets the cookie correctly.
    return JSONResponse({"message": "Session cookie should be set"})

if __name__ == "__main__":
    app.serve("127.0.0.1", 8000)

# Test with:
# curl -v -H "Host: 127.0.0.1" http://127.0.0.1:8000/
# curl -v -H "Origin: http://example.com" http://127.0.0.1:8000/
```

</details>

<details>
  <summary>Show Lifespan Example</summary>

```python
from contextlib import asynccontextmanager
from fastrapi import FastrAPI

shared = {}

@asynccontextmanager
async def lifespan(app: FastrAPI):
    shared["ready"] = True
    app.title = "FastrAPI && lifespan"
    try:
        yield
    finally:
        shared.clear()

app = FastrAPI(lifespan=lifespan)

@app.get("/health")
def health():
    return {"ready": shared.get("ready", False), "title": app.title}

app.serve("127.0.0.1", 8080)
```

If you provide `lifespan=...`, `on_startup` and `on_shutdown` handlers are not called.

</details>

<details>
  <summary>Show Startup / Shutdown Example</summary>

```python
from fastrapi import FastrAPI

events = []

def startup():
    events.append("startup")

async def shutdown():
    events.append("shutdown")

app = FastrAPI(
    on_startup=[startup],
    on_shutdown=[shutdown],
)

@app.get("/events")
def get_events():
    return {"events": events}

app.serve("127.0.0.1", 8080)
```

</details>

### Startup-Precomputed Routes

Use `cache_resp=True` only for immutable responses. FastrAPI calls the handler during startup, stores the rendered response bytes and headers, and serves that route through a no-Python Axum path.

```python
@app.get("/", cache_resp=True)
def hello():
    return {"Hello": "World"}
```

## Performance

### FastAPI vs FastrAPI (2026-12-18)

The same app on both frameworks: a sync `GET /`, an async `GET /items/{item_id}` with a query parameter, and a `POST /items` with a pydantic body. FastrAPI 0.4.0 and FastAPI 0.168.3 (uvicorn 0.58 with uvloop and httptools) were installed from PyPI with `uv`.

- **Machine:** Linux VM (Ubuntu 26.04, 12 vCPUs, 16 GB RAM). Servers pinned to 10 cores; the load generator pinned to the other 2.
- **Load:** [wrk](https://github.com/wg/wrk), 2 threads, 128 connections, 10 s per route. No errors in any run.
- **Columns:** requests per second; memory is PSS, which counts memory shared between processes once.

![Requests per second, FastRAPI vs FastAPI](readme/bench_rps.png)

![Memory under load, FastRAPI vs FastAPI](readme/bench_memory.png)

**Regular Python 3.14 (with the GIL)**

| Setup | `GET /` | `GET /items/3?q=x` | `POST /items` | Memory |
| ----- | ------: | -----------------: | ------------: | -----: |
| FastAPI, 1 worker (1 core) | 9,347 | 8,303 | 7,547 | 57 MB |
| FastAPI, 10 workers | 44,396 | 68,723 | 41,020 | 431 MB |
| **FastrAPI, 1 process, 2 threads** | **221,323** | **106,673** | **52,136** | **66 MB** |
| FastrAPI, 1 process, default threads | 93,319 | 67,474 | 50,107 | 98 MB |

**Free-threaded Python 3.14t (no GIL)**

| Setup | `GET /` | `GET /items/3?q=x` | `POST /items` | Memory |
| ----- | ------: | -----------------: | ------------: | -----: |
| FastAPI, 1 worker (1 core) | 7,106 | 8,066 | 6,158 | 109 MB |
| FastAPI, 10 workers | 43,023 | 66,848 | 37,132 | 679 MB |
| **FastrAPI, 1 process, 6 threads** | **419,744** | **693,222** | **485,074** | **115 MB** |

On one core FastrAPI serves 3.5–5x more requests than FastAPI. On regular Python, a single FastrAPI process is fastest with few threads, because every thread waits for the same GIL: set `FASTRAPI_WORKER_THREADS=2`. On free-threaded Python the threads run in parallel, so FastrAPI keeps scaling with cores while FastAPI does not. These numbers come from one shared VM; re-run them on your own hardware before relying on them.

### Benchmarking Locally

For real benchmark numbers, build the PyO3 extension in release mode first:

```bash
maturin develop --release
python benchmarks/run_benchmark.py --benchmark const --framework both
```

If you benchmark a debug build, Rust-side overhead will be much higher and the numbers will be misleading.

### Scenario results (2026-12-07)

FastrAPI only, release build, `python benchmarks/run_benchmark.py --framework fastrapi`, k6 with 20 VUs for 30 s per scenario, on Windows 11 with an AMD Ryzen 7 5800U (8 cores, 16 threads) and 15 GB of RAM.

| Scenario          | Requests/sec |
| ----------------- | ------------ |
| `const`           | 60,573       |
| `cache_resp`      | 55,788       |
| `async_basic`     | 53,616       |
| `sync_uncached`   | 51,691       |
| `query_param`     | 51,398       |
| `sync_threadpool` | 49,643       |
| `path_param`      | 48,605       |
| `pydantic_post`   | 44,030       |
| `oldstyle`        | 39,953       |
| `async_sleep`     | 19.8 (the handler sleeps on purpose) |

## FastAPI compatibility

FastAPI 0.162.0's own test suite (4,612 tests) runs against FastrAPI by mapping `fastapi.*` imports to `fastrapi.*`. On 2026-12-07, **4,214 tests passed (91.4%)**, and about 95% when tests that need packages missing from the test environment or FastAPI's private internals are left out. The remaining differences are listed in [PARITY.md](PARITY.md).

## Contributing

Contributions are welcome! Please feel free to submit a Pull Request.

- Fork the repository
- Create your feature branch (git checkout -b feature/amazing-feature)
- Commit your changes (git commit -m 'Add some amazing feature')
- Push to the branch (git push origin feature/amazing-feature)
- Open a Pull Request

Check out [CONTRIBUTING.md](CONTRIBUTING.md) for more details.

## License

This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.

## Acknowledgments

Inspired by [FastAPI](https://github.com/fastapi/fastapis)
Built with [PyO3](https://github.com/PyO3/pyo3/) and [Axum](https://github.com/tokio-rs/axum/)

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=ppmpreetham/fastrapi&type=Date)](https://star-history.com/#ppmpreetham/fastrapi&Date)

[![Ask DeepWiki](https://deepwiki.com/badge.svg)](https://deepwiki.com/ppmpreetham/fastrapi)
