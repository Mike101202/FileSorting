import unittest

from build_exchange_asset_registry import chain_id, network_identity


class AssetRegistryNetworkIdentityTests(unittest.TestCase):
    def test_common_evm_network_names_and_chain_ids_normalise_together(self):
        self.assertEqual(chain_id("ERC20"), "eip155:1")
        self.assertEqual(chain_id("1"), "eip155:1")
        self.assertEqual(chain_id("BEP20"), "eip155:56")
        self.assertEqual(chain_id("56"), "eip155:56")
        self.assertEqual(chain_id("Arbitrum One"), "eip155:42161")
        self.assertEqual(chain_id("8453"), "eip155:8453")

    def test_network_name_is_preferred_to_numeric_network_code(self):
        row = {
            "network_name": "ERC20",
            "network_code": "1",
            "raw_record": {"chainId": 1},
        }
        self.assertEqual(network_identity(row), "eip155:1")

    def test_raw_chain_name_is_used_when_normalised_fields_are_missing(self):
        row = {"raw_record": {"chainName": "BEP20", "chainId": 56}}
        self.assertEqual(network_identity(row), "eip155:56")

    def test_unknown_network_names_are_not_guessed(self):
        self.assertEqual(chain_id("Some Exchange Specific Chain"), "some exchange specific chain")

    def test_explicit_chain_id_takes_precedence_over_unknown_display_label(self):
        row = {
            "network_name": "Ethereum Mainnet (ERC20)",
            "raw_record": {"chainId": 1},
        }
        self.assertEqual(network_identity(row), "eip155:1")

    def test_conflicting_recognised_chain_id_and_network_label_are_rejected(self):
        row = {
            "network_name": "ERC20",
            "raw_record": {"chainId": 56},
        }
        self.assertIsNone(network_identity(row))

    def test_normalizer_network_code_is_used_as_chain_id(self):
        row = {"network_code": "1", "network_name": "Ethereum"}
        self.assertEqual(network_identity(row), "eip155:1")

    def test_normalizer_network_code_conflict_is_rejected(self):
        row = {"network_code": "56", "network_name": "ERC20"}
        self.assertIsNone(network_identity(row))

    def test_unknown_numeric_network_code_is_not_assumed_to_be_evm(self):
        self.assertEqual(chain_id("9999"), "9999")

    def test_conflicting_raw_chain_and_network_name_are_rejected(self):
        row = {
            "network_name": "BEP20",
            "raw_record": {"chain": "ERC20"},
        }
        self.assertIsNone(network_identity(row))

    def test_conflicting_raw_chain_id_and_network_name_are_rejected(self):
        row = {
            "network_name": "ERC20",
            "raw_record": {"chainId": 56},
        }
        self.assertIsNone(network_identity(row))

    def test_unknown_display_label_does_not_override_explicit_chain_id(self):
        row = {
            "network_name": "Exchange Mainnet",
            "raw_record": {"chainId": 1},
        }
        self.assertEqual(network_identity(row), "eip155:1")


if __name__ == "__main__":
    unittest.main()
