import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from discovery_report import read_book


class DiscoveryReportTests(unittest.TestCase):
    def test_reads_serialized_rust_level_objects(self):
        row = {
            "market": {
                "venue": "bitstamp",
                "native_symbol": "btcusd",
                "base": "BTC",
                "quote": "USD",
            },
            "bids": [{"price": "100", "amount": "0.5"}],
            "asks": [{"price": "101", "amount": "0.4"}],
            "received_at_ms": 1700000000000,
        }
        book = read_book(row)
        self.assertIsNotNone(book)
        self.assertEqual(book["bid"], 100)
        self.assertEqual(book["ask"], 101)
        self.assertEqual(book["bid_size"], 0.5)

    def test_also_accepts_ccxt_style_level_arrays(self):
        row = {
            "market": {
                "venue": "kraken",
                "native_symbol": "XBT/USD",
                "base": "BTC",
                "quote": "USD",
            },
            "bids": [["100", "0.5"]],
            "asks": [["101", "0.4"]],
            "received_at_ms": 1700000000000,
        }
        book = read_book(row)
        self.assertIsNotNone(book)
        self.assertEqual(book["bid"], 100)
        self.assertEqual(book["ask"], 101)

    def test_rejects_empty_or_incomplete_book(self):
        row = {
            "market": {"venue": "x", "native_symbol": "A/B", "base": "A", "quote": "B"},
            "bids": [],
            "asks": [{"price": "2", "amount": "1"}],
            "received_at_ms": 1700000000000,
        }
        self.assertIsNone(read_book(row))


if __name__ == "__main__":
    unittest.main()
