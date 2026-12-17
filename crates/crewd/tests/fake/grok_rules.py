"""Decides a Bash command the way Grok's rules do. Args: command, allows file, denies file.

Each file holds one rule pattern a line (the text inside `Bash(...)`). The command splits like a
shell on `&&`, `||`, `;` and `|`, spaced or not, but not inside quotes. Quotes are removed and
words joined by single spaces, so an empty `''` leaves two. A pattern matches by prefix or as a
glob over the whole text. A deny on any part or the whole command refuses it; otherwise every
part needs an allow, except `source`, which Grok runs with no rule. Exits 0 when the command
may run.
"""
import fnmatch
import sys


def parts(command):
    out, words, word, quoted = [], [], "", False
    i = 0
    while i < len(command):
        c = command[i]
        if c in "'\"":
            end = command.index(c, i + 1)
            word += command[i + 1:end]
            quoted = True
            i = end + 1
            continue
        if c == " ":
            if word or quoted:
                words.append(word)
            word, quoted = "", False
        elif c in "&|;":
            if word or quoted:
                words.append(word)
            word, quoted = "", False
            out.append(" ".join(words))
            words = []
            if command[i + 1:i + 2] in ("&", "|") and c != ";":
                i += 1
        else:
            word += c
        i += 1
    if word or quoted:
        words.append(word)
    out.append(" ".join(words))
    return out


def matches(text, patterns):
    return any(text.startswith(p) or fnmatch.fnmatchcase(text, p) for p in patterns)


def read(path):
    try:
        return [line for line in open(path).read().split("\n") if line]
    except FileNotFoundError:
        return []


def runs_unasked(segment):
    words = segment.split(" ")
    if words[0] in ("builtin", "command"):
        words = words[1:]
    return bool(words) and words[0] == "source"


command, allows, denies = sys.argv[1], read(sys.argv[2]), read(sys.argv[3])
segments = parts(command)
if matches(command, denies) or any(matches(s, denies) for s in segments):
    sys.exit(1)
sys.exit(0 if all(matches(s, allows) or runs_unasked(s) for s in segments) else 1)
