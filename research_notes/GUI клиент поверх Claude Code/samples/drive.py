import json, subprocess, sys, threading
B="/home/mike/.local/share/claude/versions/2.1.332"
args=[B,"-p","--input-format","stream-json","--output-format","stream-json","--verbose","--include-partial-messages","--replay-user-messages","--permission-prompt-tool","stdio","--model","haiku"]+sys.argv[2:]
p=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=sys.argv[1])
out=open(sys.argv[1]+"/raw.jsonl","a")
def send(o): p.stdin.write(json.dumps(o)+"\n"); p.stdin.flush(); out.write(">> "+json.dumps(o)+"\n")
send({"type":"control_request","request_id":"init1","request":{"subtype":"initialize"}})
send({"type":"user","message":{"role":"user","content":"Create file hello.txt containing 'hi' using the Write tool. Then reply 'done'."},"parent_tool_use_id":None,"session_id":""})
results=0
for line in p.stdout:
    out.write(line); out.flush()
    m=json.loads(line)
    if m.get("type")=="control_request" and m["request"].get("subtype")=="can_use_tool":
        send({"type":"control_response","response":{"subtype":"success","request_id":m["request_id"],"response":{"behavior":"allow","updatedInput":m["request"]["input"]}}})
    if m.get("type")=="result":
        results+=1
        if results==1:
            send({"type":"user","message":{"role":"user","content":"Now run `rm hello.txt` with Bash."},"parent_tool_use_id":None,"session_id":""})
        else: p.stdin.close()
p.wait(); print("exit",p.returncode); print(p.stderr.read()[:2000])
