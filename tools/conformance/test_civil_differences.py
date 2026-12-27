import unittest

from civil_differences import DAY, NS, date_at, day_index, endpoints, expected, iso


class CivilDifferences(unittest.TestCase):
    def test_year_zero_and_century_rules(self):
        for day, index in [((0, 1, 1), 0), ((0, 2, 29), 59), ((0, 12, 31), 365),
                           ((1, 1, 1), 366), ((9999, 12, 31), 3652424)]:
            self.assertEqual(day_index(day), index)
            self.assertEqual(date_at(index), day)
        for year, delta in [(0, 2), (100, 1), (400, 2), (1900, 1), (2000, 2)]:
            self.assertEqual(day_index((year, 3, 1)) - day_index((year, 2, 28)), delta)

    def test_last_nanosecond_and_negative_fraction(self):
        a = (9999, 12, 31), DAY - 1
        self.assertEqual(iso(*a), "9999-12-31T23:59:59.999999999")
        self.assertEqual(expected(a, (a[0], DAY - 2)),
                         [-1, NS - 1, 0, 0, 0, 0, -1, NS - 1])

    def test_whole_months_and_clipped_month_end(self):
        a, b = ((2024, 1, 31), 0), ((2024, 3, 30), 0)
        self.assertEqual(expected(a, b), [59 * 86400, 0, 1, 59, 1, 30, 0, 0])
        self.assertEqual(expected(b, a), [-59 * 86400, 0, -1, -59, -1, -29, 0, 0])

    def test_fixed_population_has_both_orders(self):
        data = list(endpoints())
        self.assertEqual(len(data), 4096)
        self.assertEqual(data, list(endpoints()))
        self.assertEqual(data[::2], [(b, a) for a, b in data[1::2]])
