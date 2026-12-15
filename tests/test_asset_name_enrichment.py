import unittest

from enrich_asset_names import lookup_candidate, reference_index


class AssetNameEnrichmentTests(unittest.TestCase):
    def setUp(self):
        self.index = reference_index([
            {"id": "btc-bitcoin", "name": "Bitcoin", "symbol": "BTC",
             "is_active": True, "type": "coin", "rank": 1},
            {"id": "abc-alpha", "name": "Alpha", "symbol": "ABC",
             "is_active": True, "type": "token", "rank": 100},
            {"id": "abc-beta", "name": "Beta", "symbol": "ABC",
             "is_active": True, "type": "token", "rank": 200},
            {"id": "old-oldcoin", "name": "Old Coin", "symbol": "OLD",
             "is_active": False, "type": "coin", "rank": 0},
        ])

    def test_unique_active_ticker_is_display_candidate(self):
        status, candidate, count = lookup_candidate(self.index, "btc")
        self.assertEqual(status, "unique_candidate")
        self.assertEqual(candidate["id"], "btc-bitcoin")
        self.assertEqual(candidate["name"], "Bitcoin")
        self.assertEqual(count, 1)

    def test_ambiguous_ticker_is_not_assigned_a_name(self):
        status, candidate, count = lookup_candidate(self.index, "ABC")
        self.assertEqual(status, "ambiguous")
        self.assertIsNone(candidate)
        self.assertEqual(count, 2)

    def test_inactive_reference_is_not_used(self):
        status, candidate, count = lookup_candidate(self.index, "OLD")
        self.assertEqual(status, "not_found")
        self.assertIsNone(candidate)
        self.assertEqual(count, 0)

    def test_unknown_ticker_is_not_used(self):
        self.assertEqual(lookup_candidate(self.index, "MISSING"), ("not_found", None, 0))


if __name__ == "__main__":
    unittest.main()
