import json, subprocess, sys, time
B="/home/mike/.local/share/claude/versions/2.1.332"
args=[B,"-p","--input-format","stream-json","--output-format","stream-json","--verbose","--permission-prompt-tool","stdio","--model","haiku","--resume",sys.argv[2]]
p=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=sys.argv[1])
out=open(sys.argv[1]+"/raw2.jsonl","w")
def send(o): p.stdin.write(json.dumps(o)+"\n"); p.stdin.flush(); out.write(">> "+json.dumps(o)+"\n")
send({"type":"control_request","request_id":"i1","request":{"subtype":"initialize"}})
send({"type":"control_request","request_id":"pm1","request":{"subtype":"set_permission_mode","mode":"default"}})
send({"type":"control_request","request_id":"bogus","request":{"subtype":"no_such_thing"}})
send({"type":"user","message":{"role":"user","content":"What file did you create earlier? Then create bye.txt with Write."}})
stage=0
for line in p.stdout:
    out.write(line); out.flush(); m=json.loads(line)
    if m.get("type")=="control_request" and m["request"].get("subtype")=="can_use_tool":
        send({"type":"control_response","response":{"subtype":"success","request_id":m["request_id"],"response":{"behavior":"deny","message":"User declined this file.","interrupt":False}}})
    if m.get("type")=="result":
        stage+=1
        if stage==1:
            send({"type":"user","message":{"role":"user","content":"Write a 400-word story."}})
            time.sleep(4)
            send({"type":"control_request","request_id":"int1","request":{"subtype":"interrupt"}})
        else: p.stdin.close()
p.wait(); print("exit",p.returncode, p.stderr.read()[:1000])
