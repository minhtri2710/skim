import { builtinPatternRule, type PatternRule } from "./config.ts";

const SQL_VERB = "(select|insert|update|delete|with)\\b";
/** A $name or ${expr} template substitution of something other than a SCREAMING_CASE constant (Kotlin, Scala, Dart). */
const INTERPOLATED = "\\$(\\{\\s*)?(?-i:(?![A-Z][A-Z0-9_]*\\b)[A-Za-z_])";

/**
 * The built-in pattern pack (finding ids pattern:builtin/<name>), on unless builtinPatterns: false. Each rule names
 * code that is wrong in itself, without data flow; taint rules cover request input reaching the same sinks.
 */
const RAW = [
  // hard-coded JWT signing keys: anyone with the repository can mint tokens
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "typescript",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    pattern: "$J.$F($P, \"$S\", $$$)",
    where: { J: { regex: "(?i)jwt" }, F: { regex: "^(sign|verify)$" } },
    redact: ["S"],
  },
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "python",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    any: ["jwt.encode($P, \"$S\", $$$)", "jwt.decode($P, \"$S\", $$$)"],
    redact: ["S"],
  },
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "go",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    pattern: "$T.SignedString([]byte(\"$S\"))",
    redact: ["S"],
  },
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "java",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    pattern: "Algorithm.$H(\"$S\")",
    where: { H: { regex: "^HMAC(256|384|512)$" } },
    redact: ["S"],
  },
  // TLS certificate checks turned off: any network attacker can read and change the traffic
  {
    id: "builtin/tls-verification-disabled",
    language: "typescript",
    severity: "error",
    message: "TLS certificate verification is disabled",
    any: ["{ $$$, rejectUnauthorized: false, $$$ }", "process.env.NODE_TLS_REJECT_UNAUTHORIZED = \"0\""],
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "python",
    severity: "error",
    message: "TLS certificate verification is disabled (verify=False in $R.$M)",
    pattern: "$R.$M($$$, verify=False, $$$)",
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "go",
    severity: "error",
    message: "TLS certificate verification is disabled (InsecureSkipVerify)",
    pattern: "tls.Config{$$$, InsecureSkipVerify: true, $$$}",
  },
  // fast unsalted digests for passwords: brute-forced offline in seconds
  {
    id: "builtin/weak-password-hash",
    language: "typescript",
    severity: "error",
    message: "password hashed with $ALG: use bcrypt, scrypt or argon2",
    any: ["$C.createHash(\"$ALG\").update($PW)", "createHash(\"$ALG\").update($PW)"],
    where: { ALG: { regex: "(?i)^.(md5|sha-?1).$" }, PW: { regex: "(?i)(pass|pwd)" } },
  },
  {
    id: "builtin/weak-password-hash",
    language: "python",
    severity: "error",
    message: "password hashed with $ALG: use bcrypt, scrypt or argon2",
    any: ["hashlib.$ALG($PW)", "hashlib.new($ALG, $PW)"],
    where: { ALG: { regex: "(?i)^.?(md5|sha-?1).?$" }, PW: { regex: "(?i)(pass|pwd)" } },
  },
  {
    id: "builtin/weak-password-hash",
    language: "go",
    severity: "error",
    message: "password hashed with $ALG: use bcrypt, scrypt or argon2",
    pattern: "$ALG.Sum([]byte($PW))",
    where: { ALG: { regex: "^(md5|sha1)$" }, PW: { regex: "(?i)(pass|pwd)" } },
  },
  // non-cryptographic randomness for values that must be unguessable
  {
    id: "builtin/insecure-random-token",
    language: "typescript",
    severity: "warning",
    message: "$V comes from Math.random(), which is predictable: use crypto.randomBytes or crypto.randomUUID",
    pattern: "Math.random()",
    inside: { any: ["const $V = $$$", "let $V = $$$", "var $V = $$$", "$V = $$$"] },
    where: { V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)" } },
  },
  {
    id: "builtin/insecure-random-token",
    language: "python",
    severity: "warning",
    message: "$V comes from random.$F, which is predictable: use the secrets module",
    pattern: "random.$F($$$)",
    inside: "$V = $$$",
    where: {
      F: { regex: "^(random|randint|randrange|choice|choices|sample|getrandbits)$" },
      V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|api_key)" },
    },
  },
  // SQL text built from values: injection whenever a value is not a trusted constant
  {
    id: "builtin/sql-string-building",
    language: "typescript",
    severity: "warning",
    message: "SQL built by string interpolation or concatenation in $M: pass values as query parameters",
    pattern: "$DB.$M($Q, $$$)",
    where: {
      M: { regex: "^(query|execute|raw|\\$queryRawUnsafe|\\$executeRawUnsafe|exec|run|all|get)$" },
      // a template with a substitution of something other than a SCREAMING_CASE constant, or a literal closed by its
      // own quote and followed by +
      Q: { regex: `(?i)^(\`\\s*${SQL_VERB}[\\s\\S]*\\$\\{(?-i:(?![A-Z][A-Z0-9_]*(\\[[^\\]]*\\])?\\}))|(["'])\\s*${SQL_VERB}.*?\\4\\s*\\+)` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "python",
    severity: "warning",
    message: "SQL built by string formatting in $M: pass values as query parameters",
    any: ["$C.$M($Q % $X, $$$)", "$C.$M($Q.format($$$), $$$)", "$C.$M($Q + $X, $$$)", "$C.$M(f\"$$$Q\", $$$)"],
    where: {
      M: { regex: "^(execute|executemany|executescript|raw)$" },
      Q: { regex: `(?i)^[a-z]*("""|'''|"|')\\s*${SQL_VERB}` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "go",
    severity: "warning",
    message: "SQL built with fmt.Sprintf in $M: pass values as query arguments",
    pattern: "$DB.$M($$$, fmt.Sprintf($Q, $$$), $$$)",
    where: {
      M: { regex: "^(Query|QueryRow|Exec|QueryContext|QueryRowContext|ExecContext|Prepare|PrepareContext)$" },
      Q: { regex: `(?i)^["\`]\\s*${SQL_VERB}` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "java",
    severity: "warning",
    message: "SQL built by string concatenation in $M: use a PreparedStatement with parameters",
    pattern: "$S.$M($Q, $$$)",
    where: {
      M: { regex: "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|query|queryForObject|queryForList|update|createQuery|createNativeQuery)$" },
      Q: { regex: `(?i)^"\\s*${SQL_VERB}[^"]*"\\s*\\+` },
    },
  },
  // JVM, Dart, Elixir and Swift variants of the rules above
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "kotlin",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    pattern: "Algorithm.$H(\"$S\")",
    where: { H: { regex: "^HMAC(256|384|512)$" } },
    redact: ["S"],
  },
  {
    id: "builtin/jwt-hardcoded-secret",
    language: "elixir",
    severity: "error",
    message: "JWT key is a string literal ($S): load it from configuration or a secret store",
    pattern: "Joken.Signer.create($ALG, \"$S\")",
    where: { ALG: { regex: "^\"HS(256|384|512)\"$" } },
    redact: ["S"],
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "kotlin",
    severity: "error",
    message: "TLS certificate verification is disabled ($M accepts every host)",
    pattern: "$C.$M { $$$ -> true }",
    where: { M: { regex: "^(hostnameVerifier|setHostnameVerifier|setDefaultHostnameVerifier)$" } },
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "kotlin",
    severity: "error",
    message: "TLS certificate verification is disabled (checkServerTrusted accepts every certificate)",
    pattern: "fun checkServerTrusted($A: $T, $B: $U) {}",
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "swift",
    severity: "error",
    message: "TLS certificate verification is disabled ($E)",
    pattern: "$E()",
    where: { E: { regex: "^Disabled(Trust)?Evaluator$" } },
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "dart",
    severity: "error",
    message: "TLS certificate verification is disabled (badCertificateCallback returns true)",
    pattern: "$C.badCertificateCallback = ($$$) => true",
  },
  {
    id: "builtin/tls-verification-disabled",
    language: "elixir",
    severity: "error",
    message: "TLS certificate verification is disabled (verify: :verify_none)",
    pattern: ":verify_none",
  },
  {
    id: "builtin/insecure-random-token",
    language: "kotlin",
    severity: "warning",
    message: "$V comes from Random, which is predictable: use java.security.SecureRandom",
    any: ["Random.$F($$$)", "Random().$F($$$)"],
    inside: { any: ["val $V = $$$", "var $V = $$$"] },
    where: { V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)" } },
  },
  {
    id: "builtin/insecure-random-token",
    language: "scala",
    severity: "warning",
    message: "$V comes from scala.util.Random, which is predictable: use java.security.SecureRandom",
    any: ["Random.$F", "Random().$F"],
    inside: { any: ["val $V = $$$", "var $V = $$$"] },
    where: { V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)" } },
  },
  {
    id: "builtin/insecure-random-token",
    language: "dart",
    severity: "warning",
    message: "$V comes from Random(), which is predictable: use Random.secure()",
    pattern: "Random().$F($$$)",
    inside: { any: ["final $V = $$$", "var $V = $$$"] },
    where: { V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)" } },
  },
  {
    id: "builtin/insecure-random-token",
    language: "elixir",
    severity: "warning",
    message: "$V comes from :rand, which is predictable: use :crypto.strong_rand_bytes",
    pattern: ":rand.$F($$$)",
    inside: "$V = $$$",
    where: { V: { regex: "(?i)(token|secret|nonce|otp|salt|session|password|api_key)" } },
  },
  {
    id: "builtin/sql-string-building",
    language: "kotlin",
    severity: "warning",
    message: "SQL built by string templates or concatenation in $M: use a PreparedStatement with parameters",
    pattern: "$S.$M($Q, $$$)",
    where: {
      M: { regex: "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|query|queryForObject|queryForList|update|createQuery|createNativeQuery|rawQuery|execSQL)$" },
      Q: { regex: `(?i)^("\\s*${SQL_VERB}([^"\\\\]|\\\\.)*${INTERPOLATED}|"\\s*${SQL_VERB}[^"]*"\\s*\\+)` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "scala",
    severity: "warning",
    message: "SQL built by an s/f interpolator or concatenation in $M: use parameters (or a sql\"\" interpolator that binds them)",
    pattern: "$S.$M($Q, $$$)",
    where: {
      M: { regex: "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|createQuery|createNativeQuery)$" },
      Q: { regex: `(?i)^([sf]"\\s*${SQL_VERB}.*${INTERPOLATED}|"\\s*${SQL_VERB}[^"]*"\\s*\\+)` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "dart",
    severity: "warning",
    message: "SQL built by string interpolation or concatenation in $M: pass values as query arguments",
    pattern: "$DB.$M($Q, $$$)",
    where: {
      M: { regex: "^(rawQuery|rawInsert|rawUpdate|rawDelete|execute|query)$" },
      Q: { regex: `(?i)^((["'])\\s*${SQL_VERB}.*?${INTERPOLATED}|(["'])\\s*${SQL_VERB}.*?\\4\\s*\\+)` },
    },
  },
  {
    id: "builtin/sql-string-building",
    language: "elixir",
    severity: "warning",
    message: "SQL built by string interpolation in $M: pass values as query parameters",
    any: ["Ecto.Adapters.SQL.$M($R, $Q, $$$)", "$R.$M($Q, $$$)"],
    where: {
      M: { regex: "^(query|query!|stream)$" },
      Q: { regex: `(?i)^"\\s*${SQL_VERB}.*#\\{` },
    },
  },
  // a shell parses the command: metacharacters in any argument run commands
  {
    id: "builtin/subprocess-shell",
    language: "python",
    severity: "warning",
    message: "subprocess.$F runs through a shell (shell=True): pass an argument list without shell=True",
    pattern: "subprocess.$F($$$, shell=True, $$$)",
  },
  {
    id: "builtin/subprocess-shell",
    language: "lua",
    severity: "warning",
    message: "a shell runs a command line built by concatenation ($C): validate or quote every part",
    any: ["os.execute($C)", "io.popen($C, $$$)"],
    where: { C: { regex: "\\.\\." } },
  },
];

export const BUILTIN_PATTERNS: readonly PatternRule[] = RAW.map((r) => builtinPatternRule.parse(r));
