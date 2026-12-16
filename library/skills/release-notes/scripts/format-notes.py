#!/usr/bin/env python3
# Group commit lines into Features and Other.
import sys

groups = {"feat": [], "other": []}

for line in sys.stdin:
    key = "feat" if "feat" in line else "other"
    groups[key].append(line.strip())

for name, items in groups.items():
    print(f"## {name}")
    print("\n".join(items))
