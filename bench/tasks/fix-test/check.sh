python3 -m unittest -q 2>/dev/null && ! grep -q "len(xs) - 1" calc.py && grep -q "assertEqual(mean(\[1, 2, 3, 4\]), 2.5)" test_calc.py
