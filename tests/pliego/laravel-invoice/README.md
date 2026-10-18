# Pliego Laravel invoice fixture

This pinned Laravel 13.30.0 application exercises the Blade-to-Pliego integration
without Node, Chromium, or Java.

```sh
cp .env.example .env
composer install
php artisan pliego:install
php artisan pliego:doctor
composer verify
```

`composer verify` exercises the Laravel download response and reports the retained
PDF, input bundle, scene, and PDF-structure paths. `composer render` runs the
equivalent Artisan render command, and `GET /invoice.pdf` exposes the same download
through a route.

The committed fixture uses local path repositories with physical SDK copies. A
fresh `composer install` mirrors both packages into `vendor`; changing SDK source
requires reinstalling those packages. From the repository root, verify their
locked versions, runtime files and loaded classes before native consumer checks:

```sh
python python/check_pliego_consumer_install.py --consumer tests/pliego/laravel-invoice --source-root .
```

A clean public consumer check must install the public Composer packages without
the local path repositories before it can count as distribution evidence.
