//! Stand-in for `sqls` in tests: `DBXCTR_SQLS=target/debug/examples/fake_sqls`.
//! Behaviour: `db_xctr::completion::lsp::fake`.

#[tokio::main(flavor = "current_thread")]
async fn main() {
    db_xctr::completion::lsp::fake::serve(tokio::io::stdin(), tokio::io::stdout()).await;
}
