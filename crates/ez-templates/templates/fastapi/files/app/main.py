"""{{project_name}}: {{description}}"""

from fastapi import FastAPI
from pydantic import BaseModel

app = FastAPI(title="{{project_name}}")


class Greeting(BaseModel):
    message: str


@app.get("/")
def root() -> dict[str, str]:
    return {"status": "ok"}


@app.get("/hello/{name}", response_model=Greeting)
def hello(name: str) -> Greeting:
    return Greeting(message=f"Hello, {name}!")
