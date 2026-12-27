//! The built-in pattern pack (src/rules/pattern-pack.ts; finding ids pattern:builtin/<name>), on unless
//! builtinPatterns: false. Each rule names code that is wrong in itself, without data flow; taint rules cover request
//! input reaching the same sinks.

use skim_core::js::{self, Value};

const SQL_VERB: &str = r"(select|insert|update|delete|with)\b";
/// A $name or ${expr} template substitution of something other than a SCREAMING_CASE constant (Kotlin, Scala, Dart).
const INTERPOLATED: &str = r"\$(\{\s*)?(?-i:(?![A-Z][A-Z0-9_]*\b)[A-Za-z_])";

/// The rules as written, with <SQL_VERB> and <INTERPOLATED> standing for the regex parts above.
const RAW: &str = r#"[
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "typescript",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "pattern": "$J.$F($P, \"$S\", $$$)",
    "where": {
      "J": {
        "regex": "(?i)jwt"
      },
      "F": {
        "regex": "^(sign|verify)$"
      }
    },
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "python",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "any": [
      "jwt.encode($P, \"$S\", $$$)",
      "jwt.decode($P, \"$S\", $$$)"
    ],
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "go",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "pattern": "$T.SignedString([]byte(\"$S\"))",
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "java",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "pattern": "Algorithm.$H(\"$S\")",
    "where": {
      "H": {
        "regex": "^HMAC(256|384|512)$"
      }
    },
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "typescript",
    "severity": "error",
    "message": "TLS certificate verification is disabled",
    "any": [
      "{ $$$, rejectUnauthorized: false, $$$ }",
      "process.env.NODE_TLS_REJECT_UNAUTHORIZED = \"0\""
    ]
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "python",
    "severity": "error",
    "message": "TLS certificate verification is disabled (verify=False in $R.$M)",
    "pattern": "$R.$M($$$, verify=False, $$$)"
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "go",
    "severity": "error",
    "message": "TLS certificate verification is disabled (InsecureSkipVerify)",
    "pattern": "tls.Config{$$$, InsecureSkipVerify: true, $$$}"
  },
  {
    "id": "builtin/weak-password-hash",
    "language": "typescript",
    "severity": "error",
    "message": "password hashed with $ALG: use bcrypt, scrypt or argon2",
    "any": [
      "$C.createHash(\"$ALG\").update($PW)",
      "createHash(\"$ALG\").update($PW)"
    ],
    "where": {
      "ALG": {
        "regex": "(?i)^.(md5|sha-?1).$"
      },
      "PW": {
        "regex": "(?i)(pass|pwd)"
      }
    }
  },
  {
    "id": "builtin/weak-password-hash",
    "language": "python",
    "severity": "error",
    "message": "password hashed with $ALG: use bcrypt, scrypt or argon2",
    "any": [
      "hashlib.$ALG($PW)",
      "hashlib.new($ALG, $PW)"
    ],
    "where": {
      "ALG": {
        "regex": "(?i)^.?(md5|sha-?1).?$"
      },
      "PW": {
        "regex": "(?i)(pass|pwd)"
      }
    }
  },
  {
    "id": "builtin/weak-password-hash",
    "language": "go",
    "severity": "error",
    "message": "password hashed with $ALG: use bcrypt, scrypt or argon2",
    "pattern": "$ALG.Sum([]byte($PW))",
    "where": {
      "ALG": {
        "regex": "^(md5|sha1)$"
      },
      "PW": {
        "regex": "(?i)(pass|pwd)"
      }
    }
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "typescript",
    "severity": "warning",
    "message": "$V comes from Math.random(), which is predictable: use crypto.randomBytes or crypto.randomUUID",
    "pattern": "Math.random()",
    "inside": {
      "any": [
        "const $V = $$$",
        "let $V = $$$",
        "var $V = $$$",
        "$V = $$$"
      ]
    },
    "where": {
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)"
      }
    }
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "python",
    "severity": "warning",
    "message": "$V comes from random.$F, which is predictable: use the secrets module",
    "pattern": "random.$F($$$)",
    "inside": "$V = $$$",
    "where": {
      "F": {
        "regex": "^(random|randint|randrange|choice|choices|sample|getrandbits)$"
      },
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|api_key)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "typescript",
    "severity": "warning",
    "message": "SQL built by string interpolation or concatenation in $M: pass values as query parameters",
    "pattern": "$DB.$M($Q, $$$)",
    "where": {
      "M": {
        "regex": "^(query|execute|raw|\\$queryRawUnsafe|\\$executeRawUnsafe|exec|run|all|get)$"
      },
      "Q": {
        "regex": "(?i)^(`\\s*<SQL_VERB>[\\s\\S]*\\$\\{(?-i:(?![A-Z][A-Z0-9_]*(\\[[^\\]]*\\])?\\}))|([\"'])\\s*<SQL_VERB>.*?\\4\\s*\\+)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "python",
    "severity": "warning",
    "message": "SQL built by string formatting in $M: pass values as query parameters",
    "any": [
      "$C.$M($Q % $X, $$$)",
      "$C.$M($Q.format($$$), $$$)",
      "$C.$M($Q + $X, $$$)"
    ],
    "where": {
      "M": {
        "regex": "^(execute|executemany|executescript|raw)$"
      },
      "Q": {
        "regex": "(?i)^[a-z]*(\"\"\"|'''|\"|')\\s*<SQL_VERB>"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "python",
    "severity": "warning",
    "message": "SQL built by string formatting in $M: pass values as query parameters",
    "pattern": "$C.$M(f\"$$$Q\", $$$)",
    "where": {
      "M": {
        "regex": "^(execute|executemany|executescript|raw)$"
      },
      "Q": {
        "regex": "(?i)^f(\"\"\"|'''|\"|')\\s*<SQL_VERB>([^{]|\\{\\{)*\\{(?!\\{)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "go",
    "severity": "warning",
    "message": "SQL built with fmt.Sprintf in $M: pass values as query arguments",
    "pattern": "$DB.$M($$$, fmt.Sprintf($Q, $$$), $$$)",
    "where": {
      "M": {
        "regex": "^(Query|QueryRow|Exec|QueryContext|QueryRowContext|ExecContext|Prepare|PrepareContext)$"
      },
      "Q": {
        "regex": "(?i)^[\"`]\\s*<SQL_VERB>"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "java",
    "severity": "warning",
    "message": "SQL built by string concatenation in $M: use a PreparedStatement with parameters",
    "pattern": "$S.$M($Q, $$$)",
    "where": {
      "M": {
        "regex": "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|query|queryForObject|queryForList|update|createQuery|createNativeQuery)$"
      },
      "Q": {
        "regex": "(?i)^\"\\s*<SQL_VERB>[^\"]*\"\\s*\\+"
      }
    }
  },
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "kotlin",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "pattern": "Algorithm.$H(\"$S\")",
    "where": {
      "H": {
        "regex": "^HMAC(256|384|512)$"
      }
    },
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/jwt-hardcoded-secret",
    "language": "elixir",
    "severity": "error",
    "message": "JWT key is a string literal ($S): load it from configuration or a secret store",
    "pattern": "Joken.Signer.create($ALG, \"$S\")",
    "where": {
      "ALG": {
        "regex": "^\"HS(256|384|512)\"$"
      }
    },
    "redact": [
      "S"
    ]
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "kotlin",
    "severity": "error",
    "message": "TLS certificate verification is disabled ($M accepts every host)",
    "pattern": "$C.$M { $$$ -> true }",
    "where": {
      "M": {
        "regex": "^(hostnameVerifier|setHostnameVerifier|setDefaultHostnameVerifier)$"
      }
    }
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "kotlin",
    "severity": "error",
    "message": "TLS certificate verification is disabled (checkServerTrusted accepts every certificate)",
    "pattern": "fun checkServerTrusted($A: $T, $B: $U) {}"
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "swift",
    "severity": "error",
    "message": "TLS certificate verification is disabled ($E)",
    "pattern": "$E()",
    "where": {
      "E": {
        "regex": "^Disabled(Trust)?Evaluator$"
      }
    }
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "dart",
    "severity": "error",
    "message": "TLS certificate verification is disabled (badCertificateCallback returns true)",
    "pattern": "$C.badCertificateCallback = ($$$) => true"
  },
  {
    "id": "builtin/tls-verification-disabled",
    "language": "elixir",
    "severity": "error",
    "message": "TLS certificate verification is disabled (verify: :verify_none)",
    "pattern": ":verify_none"
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "kotlin",
    "severity": "warning",
    "message": "$V comes from Random, which is predictable: use java.security.SecureRandom",
    "any": [
      "Random.$F($$$)",
      "Random().$F($$$)"
    ],
    "inside": {
      "any": [
        "val $V = $$$",
        "var $V = $$$"
      ]
    },
    "where": {
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)"
      }
    }
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "scala",
    "severity": "warning",
    "message": "$V comes from scala.util.Random, which is predictable: use java.security.SecureRandom",
    "any": [
      "Random.$F",
      "Random().$F"
    ],
    "inside": {
      "any": [
        "val $V = $$$",
        "var $V = $$$"
      ]
    },
    "where": {
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)"
      }
    }
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "dart",
    "severity": "warning",
    "message": "$V comes from Random(), which is predictable: use Random.secure()",
    "pattern": "Random().$F($$$)",
    "inside": {
      "any": [
        "final $V = $$$",
        "var $V = $$$"
      ]
    },
    "where": {
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|apikey|api_key)"
      }
    }
  },
  {
    "id": "builtin/insecure-random-token",
    "language": "elixir",
    "severity": "warning",
    "message": "$V comes from :rand, which is predictable: use :crypto.strong_rand_bytes",
    "pattern": ":rand.$F($$$)",
    "inside": "$V = $$$",
    "where": {
      "V": {
        "regex": "(?i)(token|secret|nonce|otp|salt|session|password|api_key)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "kotlin",
    "severity": "warning",
    "message": "SQL built by string templates or concatenation in $M: use a PreparedStatement with parameters",
    "pattern": "$S.$M($Q, $$$)",
    "where": {
      "M": {
        "regex": "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|query|queryForObject|queryForList|update|createQuery|createNativeQuery|rawQuery|execSQL)$"
      },
      "Q": {
        "regex": "(?i)^(\"\\s*<SQL_VERB>([^\"\\\\]|\\\\.)*<INTERPOLATED>|\"\\s*<SQL_VERB>[^\"]*\"\\s*\\+)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "scala",
    "severity": "warning",
    "message": "SQL built by an s/f interpolator or concatenation in $M: use parameters (or a sql\"\" interpolator that binds them)",
    "pattern": "$S.$M($Q, $$$)",
    "where": {
      "M": {
        "regex": "^(executeQuery|executeUpdate|execute|addBatch|prepareStatement|createQuery|createNativeQuery)$"
      },
      "Q": {
        "regex": "(?i)^([sf]\"\\s*<SQL_VERB>.*<INTERPOLATED>|\"\\s*<SQL_VERB>[^\"]*\"\\s*\\+)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "dart",
    "severity": "warning",
    "message": "SQL built by string interpolation or concatenation in $M: pass values as query arguments",
    "pattern": "$DB.$M($Q, $$$)",
    "where": {
      "M": {
        "regex": "^(rawQuery|rawInsert|rawUpdate|rawDelete|execute|query)$"
      },
      "Q": {
        "regex": "(?i)^(([\"'])\\s*<SQL_VERB>.*?<INTERPOLATED>|([\"'])\\s*<SQL_VERB>.*?\\5\\s*\\+)"
      }
    }
  },
  {
    "id": "builtin/sql-string-building",
    "language": "elixir",
    "severity": "warning",
    "message": "SQL built by string interpolation in $M: pass values as query parameters",
    "any": [
      "Ecto.Adapters.SQL.$M($R, $Q, $$$)",
      "$R.$M($Q, $$$)"
    ],
    "where": {
      "M": {
        "regex": "^(query|query!|stream)$"
      },
      "Q": {
        "regex": "(?i)^\"\\s*<SQL_VERB>.*#\\{"
      }
    }
  },
  {
    "id": "builtin/subprocess-shell",
    "language": "python",
    "severity": "warning",
    "message": "subprocess.$F runs through a shell (shell=True): pass an argument list without shell=True",
    "pattern": "subprocess.$F($$$, shell=True, $$$)"
  },
  {
    "id": "builtin/subprocess-shell",
    "language": "lua",
    "severity": "warning",
    "message": "a shell runs a command line built by concatenation ($C): validate or quote every part",
    "any": [
      "os.execute($C)",
      "io.popen($C, $$$)"
    ],
    "where": {
      "C": {
        "regex": "\\.\\."
      }
    }
  },
  {
    "id": "builtin/unsafe-deserialization",
    "language": "python",
    "severity": "error",
    "message": "$F deserializes untrusted bytes into arbitrary objects: use a data format such as JSON",
    "pattern": "pickle.$F($$$)",
    "where": {
      "F": {
        "regex": "^(load|loads)$"
      }
    }
  },
  {
    "id": "builtin/unsafe-deserialization",
    "language": "python",
    "severity": "error",
    "message": "yaml.load without a safe loader builds arbitrary objects: use yaml.safe_load",
    "any": [
      "yaml.load($A)",
      "yaml.load($A, Loader=yaml.Loader)",
      "yaml.load($A, Loader=yaml.UnsafeLoader)",
      "yaml.load($A, Loader=yaml.FullLoader)"
    ]
  },
  {
    "id": "builtin/unsafe-deserialization",
    "language": "ruby",
    "severity": "error",
    "message": "$C.load builds arbitrary objects from its input: use YAML.safe_load or JSON",
    "pattern": "$C.load($A)",
    "where": {
      "C": {
        "regex": "^(Marshal|YAML|Psych)$"
      }
    }
  },
  {
    "id": "builtin/unsafe-deserialization",
    "language": "java",
    "severity": "error",
    "message": "ObjectInputStream.readObject deserializes arbitrary classes: use a data format such as JSON or an allowlist filter",
    "pattern": "new ObjectInputStream($$$).readObject()"
  },
  {
    "id": "builtin/dynamic-eval",
    "language": "typescript",
    "severity": "error",
    "message": "eval or new Function runs code built at run time: remove it or use a data format",
    "any": [
      "eval($X)",
      "new Function($X)"
    ],
    "where": {
      "X": {
        "regex": "^[^\"'`]"
      }
    }
  },
  {
    "id": "builtin/dynamic-eval",
    "language": "python",
    "severity": "error",
    "message": "eval runs code built at run time: use ast.literal_eval or a parser",
    "pattern": "eval($X)",
    "where": {
      "X": {
        "regex": "^[^\"']"
      }
    }
  },
  {
    "id": "builtin/dynamic-eval",
    "language": "ruby",
    "severity": "error",
    "message": "eval runs code built at run time: remove it or use a data format",
    "pattern": "eval($X)",
    "where": {
      "X": {
        "regex": "^[^\"']"
      }
    }
  },
  {
    "id": "builtin/cors-credentials-wildcard",
    "language": "typescript",
    "severity": "error",
    "message": "CORS allows every origin together with credentials: list the trusted origins",
    "any": [
      "cors({ $$$, origin: \"*\", $$$, credentials: true, $$$ })",
      "cors({ $$$, credentials: true, $$$, origin: \"*\", $$$ })",
      "cors({ $$$, origin: true, $$$, credentials: true, $$$ })",
      "cors({ $$$, credentials: true, $$$, origin: true, $$$ })"
    ]
  },
  {
    "id": "builtin/unsafe-html-sink",
    "language": "typescript",
    "severity": "warning",
    "message": "innerHTML is assigned a run-time value: use textContent or sanitize it first",
    "pattern": "$E.innerHTML = $V",
    "where": {
      "V": {
        "regex": "^(?!([\"'][^\"'`]*[\"']|`[^`$]*`)$)"
      }
    }
  },
  {
    "id": "builtin/unsafe-html-sink",
    "language": "typescript",
    "severity": "warning",
    "message": "dangerouslySetInnerHTML receives a run-time value: sanitize it first",
    "pattern": "{ $$$, __html: $X, $$$ }",
    "where": {
      "X": {
        "regex": "^[^\"'`]"
      }
    }
  },
  {
    "id": "builtin/insecure-cookie",
    "language": "typescript",
    "severity": "warning",
    "message": "cookie is set without httpOnly or secure: script and plain HTTP can read it",
    "any": [
      "$R.cookie($$$, { $$$, httpOnly: false, $$$ })",
      "$R.cookie($$$, { $$$, secure: false, $$$ })"
    ]
  },
  {
    "id": "builtin/insecure-cookie",
    "language": "python",
    "severity": "warning",
    "message": "cookie is set without httponly or secure: script and plain HTTP can read it",
    "any": [
      "$R.set_cookie($$$, secure=False, $$$)",
      "$R.set_cookie($$$, httponly=False, $$$)"
    ]
  },
  {
    "id": "builtin/weak-cipher",
    "language": "typescript",
    "severity": "error",
    "message": "cipher $A is broken or unauthenticated: use aes-256-gcm or chacha20-poly1305",
    "any": [
      "$C.createCipheriv($A, $$$)",
      "$C.createCipher($A, $$$)"
    ],
    "where": {
      "A": {
        "regex": "(?i)^[\"'](des|rc4|bf|rc2)|ecb[\"']$"
      }
    }
  },
  {
    "id": "builtin/weak-cipher",
    "language": "java",
    "severity": "error",
    "message": "cipher transformation $A is broken or unauthenticated: use AES/GCM/NoPadding",
    "pattern": "Cipher.getInstance($A)",
    "where": {
      "A": {
        "regex": "(?i)^\"(DES|DESede|RC4|RC2|Blowfish)\\b|^[^\"]*(\"[^\"]*\"[^\"]*)*\"[^\"]*ECB"
      }
    }
  },
  {
    "id": "builtin/weak-cipher",
    "language": "go",
    "severity": "error",
    "message": "$P is a broken cipher: use crypto/aes with cipher.NewGCM",
    "pattern": "$P.NewCipher($$$)",
    "where": {
      "P": {
        "regex": "^(des|rc4)$"
      }
    }
  },
  {
    "id": "builtin/weak-cipher",
    "language": "python",
    "severity": "error",
    "message": "AES in ECB mode leaks plaintext patterns: use AES.MODE_GCM",
    "pattern": "AES.new($K, AES.MODE_ECB)"
  },
  {
    "id": "builtin/jwt-none-algorithm",
    "language": "typescript",
    "severity": "error",
    "message": "JWT verification accepts the none algorithm: list only signed algorithms",
    "pattern": "$J.verify($$$, { $$$, algorithms: [$$$, \"none\", $$$], $$$ })"
  },
  {
    "id": "builtin/debug-enabled",
    "language": "python",
    "severity": "warning",
    "message": "$A.run starts the server with debug=True, which exposes an interactive debugger: read it from configuration",
    "pattern": "$A.run($$$, debug=True, $$$)"
  }
]"#;

fn inner(s: &str) -> String {
    let q = js::quote(s);
    q[1..q.len() - 1].to_string()
}

/// The pack's rules, validated as the config validates a pattern rule (defaults filled in).
pub(super) fn builtin_patterns() -> &'static [Value] {
    static PACK: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        let text = RAW
            .replace("<SQL_VERB>", &inner(SQL_VERB))
            .replace("<INTERPOLATED>", &inner(INTERPOLATED));
        let rules: Vec<serde_json::Value> =
            serde_json::from_str(&text).expect("built-in pattern pack JSON");
        rules
            .into_iter()
            .map(|r| {
                crate::config::builtin_pattern(&r.into())
                    .unwrap_or_else(|e| panic!("built-in pattern rule: {e}"))
            })
            .collect()
    });
    &PACK
}
