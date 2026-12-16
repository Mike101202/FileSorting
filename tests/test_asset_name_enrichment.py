import unittest

from enrich_asset_names import (
    combine_reference_indexes,
    lookup_candidate,
    reference_index,
)


class AssetNameEnrichmentTests(unittest.TestCase):
    def setUp(self):
        self.paprika = reference_index([
            {"id": "btc-bitcoin", "name": "Bitcoin", "symbol": "BTC",
             "is_active": True, "type": "coin", "rank": 1},
            {"id": "abc-alpha", "name": "Alpha", "symbol": "ABC",
             "is_active": True, "type": "token", "rank": 100},
            {"id": "abc-beta", "name": "Beta", "symbol": "ABC",
             "is_active": True, "type": "token", "rank": 200},
            {"id": "old-oldcoin", "name": "Old Coin", "symbol": "OLD",
             "is_active": False, "type": "coin", "rank": 0},
        ], "coinpaprika")

    def test_unique_active_ticker_is_display_candidate(self):
        status, candidate, count = lookup_candidate(self.paprika, "btc")
        self.assertEqual(status, "unique_candidate")
        self.assertEqual(candidate["id"], "btc-bitcoin")
        self.assertEqual(candidate["name"], "Bitcoin")
        self.assertEqual(count, 1)

    def test_ambiguous_ticker_is_not_assigned_a_name(self):
        status, candidate, count = lookup_candidate(self.paprika, "ABC")
        self.assertEqual(status, "ambiguous")
        self.assertIsNone(candidate)
        self.assertEqual(count, 2)

    def test_inactive_reference_is_not_used(self):
        status, candidate, count = lookup_candidate(self.paprika, "OLD")
        self.assertEqual(status, "not_found")
        self.assertIsNone(candidate)
        self.assertEqual(count, 0)

    def test_unknown_ticker_is_not_used(self):
        self.assertEqual(lookup_candidate(self.paprika, "MISSING"), ("not_found", None, 0))

    def test_same_name_from_two_providers_is_one_display_candidate(self):
        lore = reference_index([
            {"id": "90", "name": "Bitcoin", "symbol": "BTC", "rank": 1},
        ], "coinlore")
        combined = combine_reference_indexes([
            ("coinpaprika", self.paprika), ("coinlore", lore)
        ])
        status, candidate, count = lookup_candidate(combined, "BTC")
        self.assertEqual(status, "unique_candidate")
        self.assertEqual(candidate["name"], "Bitcoin")
        self.assertEqual(set(candidate["sources"]), {"coinpaprika", "coinlore"})
        self.assertEqual(candidate["reference_ids"]["coinlore"], ["90"])
        self.assertEqual(count, 1)

    def test_conflicting_names_across_providers_remain_ambiguous(self):
        lore = reference_index([
            {"id": "77", "name": "Different Bitcoin", "symbol": "BTC"},
        ], "coinlore")
        combined = combine_reference_indexes([
            ("coinpaprika", self.paprika), ("coinlore", lore)
        ])
        status, candidate, count = lookup_candidate(combined, "BTC")
        self.assertEqual(status, "ambiguous")
        self.assertIsNone(candidate)
        self.assertEqual(count, 2)


if __name__ == "__main__":
    unittest.main()
