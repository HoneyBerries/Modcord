fn main() {
    // `sqlx::migrate!` embeds the migrations, and cargo can't otherwise tell that one was added.
    println!("cargo:rerun-if-changed=migrations");
}
