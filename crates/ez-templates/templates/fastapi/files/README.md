# {{project_name}}

{{description}}

Requires [uv](https://docs.astral.sh/uv/).

```sh
uv sync                              # install dependencies into .venv
uv run fastapi dev app/main.py       # dev server with reload on http://127.0.0.1:8000
uv run pytest                        # tests
```

Interactive API docs are served at `/docs`.
{{#if use_docker}}

## Docker

```sh
docker build -t {{project_name}} .
docker run --rm -p 8000:8000 {{project_name}}
```
{{/if}}
