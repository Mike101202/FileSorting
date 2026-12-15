#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdapterKind {
    CcxtProMultiSymbol,
    NativeWebSocket,
}

#[derive(Clone, Copy, Debug)]
pub struct Venue {
    pub id: &'static str,
    pub display_name: &'static str,
    pub adapter: AdapterKind,
}

pub fn planned_venues() -> Vec<Venue> {
    use AdapterKind::{CcxtProMultiSymbol, NativeWebSocket};
    vec![
        Venue {
            id: "binance",
            display_name: "Binance",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "bybit",
            display_name: "Bybit",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "bitstamp",
            display_name: "Bitstamp",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "bitget",
            display_name: "Bitget",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "coinbase",
            display_name: "Coinbase",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "okx",
            display_name: "OKX",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "kraken",
            display_name: "Kraken",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "mexc",
            display_name: "MEXC",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "gate",
            display_name: "Gate.io",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "kucoin",
            display_name: "KuCoin",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "cryptocom",
            display_name: "Crypto.com",
            adapter: CcxtProMultiSymbol,
        },
        Venue {
            id: "coinjar",
            display_name: "CoinJar",
            adapter: NativeWebSocket,
        },
        Venue {
            id: "btcmarkets",
            display_name: "BTC Markets",
            adapter: NativeWebSocket,
        },
    ]
}
