import assignments
import ndrows
import queryrows
import semicolon

assert ndrows.decode("1\n2") == [1, 2]
assert semicolon.decode("a;b") == [["a", "b"]]
assert assignments.decode("x = 2") == [("x", "2")]
assert queryrows.decode("?x=1&y=2") == [("x", "1"), ("y", "2")]
print("smoke passed")
