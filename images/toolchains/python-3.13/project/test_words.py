import unittest

import words


class CountTest(unittest.TestCase):
    def test_counts_each_word(self) -> None:
        self.assertEqual(words.count("a box in a box"), {"a": 2, "box": 2, "in": 1})
