mkdir -p app
cat > app/db.py <<'PY'
def fetch_usr(uid):
    return {"id": uid}
PY
cat > app/views.py <<'PY'
from app.db import fetch_usr

def show(uid):
    return fetch_usr(uid)["id"] == uid
PY
cat > app/__init__.py <<'PY'
PY
cat > main.py <<'PY'
from app.views import show
from app.db import fetch_usr
assert fetch_usr(3)["id"] == 3
print("ok" if show(7) else "bad")
PY
