"""Generate a reproducible mix of synthetic logs, JSON and multilingual prose."""
import json
import random
import sys

rng = random.Random(5412)
sentences = [
    "The morning train was late. Why is everyone still waiting?",
    "Привіт, світ! Київ зустрічає гостей. У липні тепло.",
    "Καλημέρα κόσμος! Το τρένο έφτασε στην Αθήνα.",
    "今日はいい天気です。東京から京都まで電車で行きます。",
    "مرحبا بالعالم ١٢٣٤. שלום עולם! كيف حالك؟",
    "Le café ouvre à huit heures. Un résumé naïf — déjà vu.",
    "Über die Straße gehen drei Kinder. Kelvin and ſervice 😀",
    "数据已经更新。用户可以在这里查看今天的新闻。",
]
for i in range(int(sys.argv[1]) if len(sys.argv) > 1 else 12000):
    msg = rng.choice(sentences)
    code = rng.choice([200, 201, 404, 500, 503])
    path = f"/api/v2/users/{i}"
    if i % 3 == 0:
        print(json.dumps(dict(user_id=i, status=code, path=path, ok=code<400,
                              tags=[1,2,3], message=msg), ensure_ascii=False))
    elif i % 3 == 1:
        method = rng.choice(["GET", "POST", "PATCH"])
        level = "INFO" if code < 400 else "ERROR"
        print(f"{level} 2026-12-14T12:{i%60:02d}:08.324Z 10.0.2.{i%255} {method} {path} HTTP/1.1 {code} user=alex{i} pid={i} {i%300}.5ms network service request {i:016x}")
    else:
        print(msg, rng.choice(sentences))
