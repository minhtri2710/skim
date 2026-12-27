//! The built-in pattern pack's defensive rules: each positive finding and each lookalike that must stay silent, in one
//! project checked with builtinPatterns on.

mod support;

use skim::tmpdir::TmpDir;
use support::skim;

const FILES: &[(&str, &str)] = &[
    (
        "a.py",
        "import yaml, pickle\ndef a(s): return yaml.load(s)\ndef a2(s): return yaml.load(s, Loader=yaml.Loader)\ndef a3(s): return yaml.load(s, Loader=yaml.SafeLoader)\ndef a4(s): return yaml.safe_load(s)\ndef b(d): return pickle.loads(d)\ndef c(code): return eval(code)\ndef c2(): return eval(\"1+1\")\ndef d(r): r.set_cookie(\"sid\", \"x\", secure=False)\ndef d2(r): r.set_cookie(\"sid\", \"x\", secure=True, httponly=True)\ndef e(app): app.run(debug=True)\ndef e2(app): app.run(port=1)\ndef f(k, AES): return AES.new(k, AES.MODE_ECB)\ndef f2(k, AES): return AES.new(k, AES.MODE_GCM)\ndef g(db): db.execute(f\"SELECT 1\")\ndef g2(db): db.execute(f\"SELECT '{{}}'\")\ndef g3(db, x): db.execute(f\"SELECT '{{' || {x}\")\ndef g4(db, x): db.execute(f\"SELECT * FROM \" + x)\n",
    ),
    (
        "b.ts",
        "import cors from \"cors\";\ndeclare const app: any, el: any, res: any, crypto: any, jwt: any, input: string;\napp.use(cors({ origin: \"*\", credentials: true }));\napp.use(cors({ credentials: true, origin: true }));\napp.use(cors({ origin: \"https://a.example\", credentials: true }));\napp.use(cors({ origin: \"*\" }));\nel.innerHTML = input;\nel.innerHTML = \"<b>static</b>\";\nconst bad = eval(input);\nconst ok = eval(\"1+1\");\nconst f = new Function(input);\nres.cookie(\"sid\", \"x\", { httpOnly: false });\nres.cookie(\"sid\", \"x\", { httpOnly: true, secure: true });\njwt.verify(input, \"k\" + input, { algorithms: [\"none\"] });\njwt.verify(input, input, { algorithms: [\"HS256\"] });\ncrypto.createCipheriv(\"des-ecb\", input, null);\ncrypto.createCipheriv(\"aes-256-gcm\", input, input);\n",
    ),
    (
        "x.tsx",
        "declare const input: string;\nexport const X = <div dangerouslySetInnerHTML={{ __html: input }} />;\nexport const Y = <div dangerouslySetInnerHTML={{ __html: \"<b>x</b>\" }} />;\n",
    ),
    (
        "C.java",
        "import javax.crypto.Cipher;\nimport java.io.*;\nclass C {\n  void a() throws Exception { Cipher.getInstance(\"DES/ECB/PKCS5Padding\"); }\n  void b() throws Exception { Cipher.getInstance(\"AES/GCM/NoPadding\"); }\n  void d(InputStream in) throws Exception { new ObjectInputStream(in).readObject(); }\n  void e(String ecbName) throws Exception { Cipher.getInstance(ecbName); }\n  void f(String ecbMode) throws Exception { Cipher.getInstance(\"AES/\" + ecbMode); }\n  void g(String alg) throws Exception { Cipher.getInstance(alg + \"/ECB/PKCS5Padding\"); }\n}\n",
    ),
    (
        "d.go",
        "package main\nimport (\"crypto/des\"; \"crypto/rc4\"; \"crypto/aes\")\nfunc f(k []byte) { des.NewCipher(k); rc4.NewCipher(k); aes.NewCipher(k) }\n",
    ),
    (
        "q.dart",
        "void a(db) { db.rawQuery(\"SELECT 1 + 2\"); }\nvoid b(db, x) { db.rawQuery(\"SELECT * FROM t WHERE a = \" + x); }\nvoid c(db, x) { db.rawQuery('SELECT $x'); }\n",
    ),
    (
        "r.rb",
        "def a(s); YAML.load(s); end\ndef b(s); YAML.safe_load(s); end\ndef c(s); Marshal.load(s); end\ndef d(s); eval(s); end\ndef e; eval(\"1+1\"); end\n",
    ),
];

#[test]
fn new_builtin_rules_flag_the_unsafe_form_and_not_the_safe_one() {
    let root = TmpDir::canonical("builtin-pack");
    std::fs::create_dir_all(&*root).unwrap();
    for (path, text) in FILES {
        std::fs::write(root.join(path), text).unwrap();
    }
    let run = skim(&root, &["check", "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
    // a message names no metavariable its rule leaves unbound
    for f in json["data"]["findings"].as_array().unwrap() {
        let message = f["message"].as_str().unwrap();
        assert!(!message.contains("$E"), "{message}");
    }
    let mut got: Vec<String> = json["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| {
            let rule = f["ruleId"].as_str()?.strip_prefix("pattern:builtin/")?;
            Some(format!(
                "{} {}:{}",
                rule,
                f["location"]["file"].as_str()?,
                f["location"]["startLine"]
            ))
        })
        .collect();
    got.sort();
    let mut want: Vec<String> = [
        "cors-credentials-wildcard b.ts:3",
        "cors-credentials-wildcard b.ts:4",
        "debug-enabled a.py:11",
        "dynamic-eval a.py:7",
        "dynamic-eval b.ts:11",
        "dynamic-eval b.ts:9",
        "dynamic-eval r.rb:4",
        "insecure-cookie a.py:9",
        "insecure-cookie b.ts:12",
        "jwt-none-algorithm b.ts:14",
        "sql-string-building a.py:17",
        "sql-string-building a.py:18",
        "sql-string-building q.dart:2",
        "sql-string-building q.dart:3",
        "unsafe-deserialization a.py:2",
        "unsafe-deserialization a.py:3",
        "unsafe-deserialization a.py:6",
        "unsafe-deserialization C.java:6",
        "unsafe-deserialization r.rb:1",
        "unsafe-deserialization r.rb:3",
        "unsafe-html-sink b.ts:7",
        "unsafe-html-sink x.tsx:2",
        "weak-cipher a.py:13",
        "weak-cipher b.ts:16",
        "weak-cipher C.java:4",
        "weak-cipher C.java:9",
        "weak-cipher d.go:3",
        "weak-cipher d.go:3",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    want.sort();
    assert_eq!(got, want);
}
