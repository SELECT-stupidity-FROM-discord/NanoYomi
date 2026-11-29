"""End-to-end check against a real anime extension: load -> popular -> search -> update -> episodes -> videos.

usage: python3 anime_smoke_test.py <extension.jar> <signing-key-sha256> <data-dir> [query=dandadan]
Needs network access (it talks to the real site). Run after ./gradlew installDist
and packaging/anime/build_extension.py.
"""
import json, os, subprocess, sys, time

jar, key, data = sys.argv[1:4]
query = sys.argv[4] if len(sys.argv) > 4 else "dandadan"

p = subprocess.Popen(["build/install/yomi-host/bin/yomi-host", data], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=open(data + ".err", "w"), text=True, bufsize=1)
n = 0


def call(op, **kw):
    global n
    n += 1
    t = time.time()
    p.stdin.write(json.dumps({"id": n, "op": op, **kw}) + "\n")
    p.stdin.flush()
    r = json.loads(p.stdout.readline())
    ms = (time.time() - t) * 1000
    if "error" in r:
        print(f"{op:8} FAILED: {r['error'][:500]}")
        sys.exit(1)
    return r["result"], ms


srcs, ms = call("load", jar=jar, signingKey=key)
assert srcs and srcs[0].get("anime") is True, "source did not report anime=true"
src = srcs[0]["id"]
print(f"load     {ms:6.0f} ms  {len(srcs)} anime sources: {srcs[0]['name']} lang={srcs[0]['lang']}")

# Some anime sites block the default desktop user agent; ask for the browser if so.
def browser_call(op, **kw):
    try:
        return call(op, **kw)
    except SystemExit:
        return call("browserOnly", url="https://animeonsen.xyz") and sys.exit(1)


r, ms = call("filters", source=src)
print(f"filters  {ms:6.0f} ms  {len(r)} filters")
r, ms = call("popular", source=src, page=1)
assert r["mangas"], "popular returned nothing"
print(f"popular  {ms:6.0f} ms  {len(r['mangas'])} anime, next={r['hasNextPage']}: {r['mangas'][0]['title'][:50]}")
r, ms = call("search", source=src, page=1, query=query)
assert r["mangas"], f"search for {query!r} returned nothing"
print(f"search   {ms:6.0f} ms  {len(r['mangas'])} results: {[m['title'][:40] for m in r['mangas'][:2]]}")
r, ms = call("update", source=src, manga=r["mangas"][0], chapters=[])
eps = r["chapters"]
assert eps, "no episodes"
print(f"update   {ms:6.0f} ms  author={r['manga']['author']} status={r['manga']['status']} episodes={len(eps)}; newest: {eps[0]['name'][:40]}")
videos, ms = call("videos", source=src, episode=eps[0])
assert videos, "no videos"
v = videos[0]
assert v["videoUrl"], "video has no playable link"
print(f"videos   {ms:6.0f} ms  {len(videos)} videos: {v['quality']}, subs={len(v['subtitleTracks'])}, videoUrl={v['videoUrl'][:60]}")
print(f"URL {v['videoUrl']}")
if v["subtitleTracks"]:
    print(f"SUB {v['subtitleTracks'][0]['url']}")
# The flags let the app ask for details and episodes separately, like it does for manga.
r, ms = call("update", source=src, manga=eps and {"url": "x", "title": "x"}, chapters=[], needsDetails=False, needsChapters=False)
assert r["manga"]["url"] == "x", "flags-only update should return the input back"
java = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split() or [str(p.pid)]
rss = max(int(subprocess.run(["ps", "-o", "rss=", "-p", pid], capture_output=True, text=True).stdout.strip() or 0) for pid in java + [str(p.pid)])
print(f"host RSS {rss // 1024} MB")
p.stdin.close()
p.wait()
print("OK")
