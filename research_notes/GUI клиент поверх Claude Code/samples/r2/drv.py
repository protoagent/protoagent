# usage: drv.py <scenario> <cwd> <out.jsonl> [extra args...]
import json, subprocess, sys, threading, time
B="/home/mike/.local/share/claude/versions/2.1.332"
sc,cwd,outp=sys.argv[1:4]; extra=sys.argv[4:]
args=[B,"-p","--input-format","stream-json","--output-format","stream-json","--verbose","--permission-prompt-tool","stdio","--model","haiku"]+extra
p=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=cwd)
out=open(outp,"w")
def send(o): p.stdin.write(json.dumps(o)+"\n"); p.stdin.flush(); out.write(">> "+json.dumps(o)+"\n"); out.flush()
def user(t): send({"type":"user","message":{"role":"user","content":t}})
def ctl(rid,req): send({"type":"control_request","request_id":rid,"request":req})
threading.Timer(150,p.kill).start()
ctl("i1",{"subtype":"initialize"})
stage=0; cans=0
if sc=="perm":
    ctl("m1",{"subtype":"set_model","model":"sonnet"}); ctl("m2",{"subtype":"set_model","model":"no-such-model-x"}); ctl("m3",{"subtype":"set_model","model":"haiku"})
    user("Run exactly this Bash command: touch t1.txt")
elif sc=="cancel": user("Create file c.txt containing x, using the Write tool.")
else: user(__import__("os").environ.get("MSG","Reply with one word: "+sc))
for line in p.stdout:
    out.write(line); out.flush(); m=json.loads(line)
    if m.get("type")=="control_request" and m["request"].get("subtype")=="can_use_tool":
        cans+=1; r=m["request"]
        if sc=="perm":
            send({"type":"control_response","response":{"subtype":"success","request_id":m["request_id"],"response":{"behavior":"allow","updatedInput":r["input"],"updatedPermissions":[s for s in r.get("permission_suggestions",[]) if not __import__("os").environ.get("ONLY") or s["type"]==__import__("os").environ["ONLY"]]}}})
        elif sc=="cancel":
            time.sleep(1); ctl("int1",{"subtype":"interrupt"})
        else:
            send({"type":"control_response","response":{"subtype":"success","request_id":m["request_id"],"response":{"behavior":"allow","updatedInput":r["input"]}}})
    if m.get("type")=="result":
        stage+=1
        if sc=="perm" and stage==1: user("Run exactly the same Bash command again: touch t1.txt")
        elif sc=="cancel" and stage==1:
            time.sleep(3); p.stdin.close()
        else: p.stdin.close()
p.wait(); print("exit",p.returncode,"can_use_tool:",cans,"stderr:",p.stderr.read()[:800])
