import importlib.util
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).resolve().parents[1] / "build_exchange_asset_registry.py"
SPEC = importlib.util.spec_from_file_location("asset_registry_builder", MODULE_PATH)
BUILDER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUILDER)


class CuratedNameIdentityTests(unittest.TestCase):
    def test_exact_native_code_and_name_are_verified(self):
        for code, name in [
            ("BTC", "Bitcoin"),
            ("ETH", "Ethereum"),
            ("DOGE", "Dogecoin"),
            ("LTC", "Litecoin"),
            ("ADA", "Cardano"),
            ("SOL", "Solana"),
            ("XRP", "Ripple"),
        ]:
            with self.subTest(code=code):
                self.assertIsNotNone(BUILDER.curated_name_identity(code, name))

    def test_major_stablecoin_requires_matching_name(self):
        self.assertEqual(
            BUILDER.curated_name_identity("USDT", "Tether")["asset_class"],
            "stablecoin",
        )
        self.assertIsNone(BUILDER.curated_name_identity("USDT", "USD Coin"))

    def test_ticker_alone_never_verifies_identity(self):
        self.assertIsNone(BUILDER.curated_name_identity("BTC", None))
        self.assertIsNone(BUILDER.curated_name_identity("BTC", ""))
        self.assertIsNone(BUILDER.curated_name_identity("BTC", "Bitcoin Cash"))
        self.assertIsNone(BUILDER.curated_name_identity("XRP", "XRP"))
        self.assertIsNone(BUILDER.curated_name_identity("DAI", "DAI"))

    def test_wrapped_asset_is_not_collapsed_into_underlying_asset(self):
        self.assertIsNone(BUILDER.curated_name_identity("WBTC", "Wrapped Bitcoin"))
        self.assertIsNone(BUILDER.curated_name_identity("WETH", "Wrapped Ether"))


if __name__ == "__main__":
    unittest.main()
