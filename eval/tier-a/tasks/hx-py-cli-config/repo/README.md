# app

Service configuration with a small command line entry point.

- `app/defaults.py` — the built-in defaults and the frozen `Config` type.
- `app/loader.py` — reads the JSON config file.
- `app/env.py` — maps `APP_*` environment variables onto config keys.
- `app/cli.py` — argparse flags and `main()`, which resolves everything.

```sh
python3 -m unittest discover -s tests -q
```
