# Docker Compose for {{project_name}}

```sh
docker compose up -d{{#if build_app}} --build{{/if}}    # start
docker compose logs -f              # follow logs
docker compose down                 # stop (add -v to delete volumes)
```

Services:
{{#if build_app}}
* `app`: built from `./Dockerfile`, on http://localhost:{{app_port}}
{{/if}}
{{#if use_postgres}}
* `postgres`: PostgreSQL 17 on localhost:5432 (credentials in `.env`, see `.env.example`)
{{/if}}
{{#if use_redis}}
* `redis`: Redis 7 on localhost:6379
{{/if}}
