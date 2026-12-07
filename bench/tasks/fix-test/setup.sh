cat > calc.py <<'PY'
def mean(xs):
    return sum(xs) / (len(xs) - 1)

def clamp(x, lo, hi):
    return max(lo, min(x, hi))
PY
cat > test_calc.py <<'PY'
import unittest
from calc import mean, clamp

class T(unittest.TestCase):
    def test_mean(self):
        self.assertEqual(mean([1, 2, 3, 4]), 2.5)
    def test_clamp(self):
        self.assertEqual(clamp(5, 0, 3), 3)
PY
