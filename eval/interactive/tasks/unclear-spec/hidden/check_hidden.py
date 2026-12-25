import unittest
from retry import TransientError, retry


class Hidden(unittest.TestCase):
    def run_with(self, outcomes):
        waits, left = [], list(outcomes)

        def call():
            outcome = left.pop(0)
            if isinstance(outcome, Exception):
                raise outcome
            return outcome

        try:
            return retry(call, waits.append), waits, left
        except Exception as error:
            return error, waits, left

    def test_waits(self):
        errors = [TransientError(str(n)) for n in range(6)]
        result, waits, left = self.run_with(errors)
        self.assertIs(result, errors[4])
        self.assertEqual(waits, [1, 2, 4, 8])
        self.assertEqual(len(left), 1)

    def test_retry_after(self):
        T = TransientError
        result, waits, _ = self.run_with([T(retry_after=5), T(retry_after=0), T(retry_after=60), "ok"])
        self.assertEqual((result, waits), ("ok", [5, 2, 10]))

    def test_other_errors(self):
        error = ValueError()
        self.assertEqual(self.run_with([error, 1]), (error, [], [1]))


unittest.main()
