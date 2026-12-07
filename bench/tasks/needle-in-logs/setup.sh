mkdir -p logs
python3 - <<'PY'
import random
random.seed(7)
for f in range(6):
    with open(f"logs/svc-{f}.log", "w") as fh:
        for i in range(4000):
            rid = f"{random.getrandbits(48):012x}"
            code = "OK" if random.random() > 0.05 else f"E{random.randint(1000, 4470)}"
            fh.write(f"2026-12-07T10:{i%60:02d}:00Z svc-{f} req={rid} status={code} latency={random.randint(3,900)}ms\n")
    if f == 4:
        with open(f"logs/svc-{f}.log", "a") as fh:
            fh.write("2026-12-07T11:00:00Z svc-4 req=deadbeef4471 status=E4471 latency=12ms\n")
PY
