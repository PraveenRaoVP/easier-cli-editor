# {{project_name}}

A [Laravel](https://laravel.com) application.

ez created this directory with only this README and `.ez/tasks.toml`; the application itself is
the official skeleton, fetched by the post-create step:

```sh
composer create-project laravel/laravel .laravel-skeleton
rm .laravel-skeleton/README.md && cp -a .laravel-skeleton/. . && rm -rf .laravel-skeleton
```

Requires PHP 8.2+ and [Composer](https://getcomposer.org).
{{#if database != "sqlite"}}
Database: set `DB_CONNECTION={{database}}` and the `DB_*` credentials in `.env`, then run
`php artisan migrate`.
{{/if}}

```sh
php artisan serve        # http://127.0.0.1:8000
php artisan test         # tests
npm install && npm run dev   # front-end assets with Vite
```
