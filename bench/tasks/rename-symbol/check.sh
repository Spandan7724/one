! grep -rq "fetch_usr" --include=*.py . && [ "$(python3 main.py)" = ok ]
