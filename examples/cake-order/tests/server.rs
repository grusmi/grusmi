use std::fs;

use serde_json::{Value, json};
use stock_mcp::Stock;
use tempfile::TempDir;

struct Shop {
    folder: TempDir,
    stock: Stock,
}

impl Shop {
    fn with(shelf: &str) -> Shop {
        let folder = TempDir::new().unwrap();
        fs::write(folder.path().join("stock.txt"), shelf).unwrap();
        let stock = Stock::in_folder(folder.path().to_path_buf());
        Shop { folder, stock }
    }

    fn ask(&self, method: &str, params: &Value) -> Value {
        let question = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        let answer = self.stock.answer(&question.to_string()).unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["id"], 7);
        answer
    }

    fn call(&self, tool: &str, arguments: &Value) -> (bool, String) {
        let params = json!({ "name": tool, "arguments": arguments });
        let result = &self.ask("tools/call", &params)["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (result["isError"] == false, text.to_owned())
    }

    fn shelf(&self) -> String {
        fs::read_to_string(self.folder.path().join("stock.txt")).unwrap()
    }
}

#[test]
fn what_is_set_aside_leaves_the_shelf() {
    let shop = Shop::with("rye bread 7\nsponge 4\n");
    let count = |product: &str| shop.call("count", &json!({ "product": product }));
    assert_eq!(count("rye bread"), (true, "7 rye bread left".to_owned()));
    let reserve =
        |amount: Value| shop.call("reserve", &json!({ "product": "sponge", "amount": amount }));
    let (is_done, told) = reserve(json!(3));
    assert!(is_done && told == "3 sponge set aside, 1 left", "{told}");
    assert_eq!(shop.shelf(), "rye bread 7\nsponge 1\n");
    for (amount, problem) in [
        (json!(2), "only 1 sponge left"),
        (json!(0), "1 or more"),
        (json!(-1), "1 or more"),
        (json!("1"), "1 or more"),
    ] {
        let (is_done, told) = reserve(amount);
        assert!(!is_done && told.contains(problem), "{told}");
    }
    assert!(!count("gold").0);
    assert_eq!(shop.shelf(), "rye bread 7\nsponge 1\n");
    assert_eq!(shop.call("list", &json!({})).1, shop.shelf());
    assert!(shop.call("empty", &json!({})).0);
    assert_eq!(shop.shelf(), "");
}

#[test]
fn it_answers_what_it_knows_and_refuses_the_rest() {
    let shop = Shop::with("not a product\n");
    let found = &shop.ask("server/discover", &json!({}))["result"];
    assert_eq!(found["supportedVersions"], json!(["2026-07-28"]));
    let tools = &shop.ask("tools/list", &json!({}))["result"]["tools"];
    assert_eq!(tools.as_array().unwrap().len(), 4);
    assert_eq!(shop.ask("initialize", &json!({}))["error"]["code"], -32_601);
    assert_eq!(
        shop.stock
            .answer(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#),
        None
    );
    assert_eq!(shop.stock.answer("not json"), None);
    let (is_done, told) = shop.call("count", &json!({ "product": "sponge" }));
    assert!(!is_done && told.contains("not a product"), "{told}");
    assert!(!shop.call("pay", &json!({})).0);
}
