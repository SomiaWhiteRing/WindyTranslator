"""Exact multi-pattern lookup for the bitmap fonts."""

import sys
from collections import deque


class _PythonAutomaton:
    """Only the add/compile/iterate subset used by the picture recognizers."""

    def __init__(self):
        self.words = {}
        self.edges = [{}]
        self.outputs = [[]]
        self.failure = [0]

    def __contains__(self, word):
        return word in self.words

    def add_word(self, word, value):
        self.words[word] = value

    def make_automaton(self):
        for word, value in self.words.items():
            node = 0
            for character in word:
                child = self.edges[node].get(character)
                if child is None:
                    child = self.edges[node][character] = len(self.edges)
                    self.edges.append({})
                    self.outputs.append([])
                    self.failure.append(0)
                node = child
            self.outputs[node].append(value)

        pending = deque(self.edges[0].values())
        while pending:
            node = pending.popleft()
            for character, child in self.edges[node].items():
                tail = self.failure[node]
                while tail and character not in self.edges[tail]:
                    tail = self.failure[tail]
                tail = self.edges[tail].get(character, 0)
                self.failure[child] = tail
                self.outputs[child].extend(self.outputs[tail])
                pending.append(child)

    def iter(self, text):
        node = 0
        for at, character in enumerate(text):
            while node and character not in self.edges[node]:
                node = self.failure[node]
            node = self.edges[node].get(character, 0)
            for value in self.outputs[node]:
                yield at, value


if getattr(sys, "_is_gil_enabled", lambda: True)():
    from ahocorasick import Automaton
else:
    # Ordinary pyahocorasick builds can turn the GIL back on at import time.
    Automaton = _PythonAutomaton
