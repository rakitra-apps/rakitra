import socket,struct,json,subprocess,sys,os,uuid
sock_path=sys.argv[1]
def call(body):
    s=socket.socket(socket.AF_UNIX); s.connect(sock_path)
    p=json.dumps({"v":13,"id":str(uuid.uuid7() if hasattr(uuid,'uuid7') else "01890a5d-ac96-774b-bcce-b302099a8057"),"body":body}).encode()
    s.sendall(struct.pack(">I",len(p))+p)
    n=struct.unpack(">I",s.recv(4))[0]; d=b""
    while len(d)<n: d+=s.recv(n-len(d))
    return d.decode()
host=sys.argv[2]
key=open("key.pem").read(); chain=open("cert.pem").read()
print(call({"put_certificate":{"host":host,"id":"0193a0b8-7c00-7000-8000-000000000001","chain":chain,"key":key}}))
routes=[]
for i,(h,port) in enumerate([("pentest.test",20000)]):
    routes.append({"app_id":"01890a5d-ac96-774b-bcce-b302099a%04x"%(i+1),"host":h,"path_prefix":"/","strip_prefix":False,"upstreams":[{"loopback":port}]})
print(call({"apply_routes":{"revision":1,"routes":routes}}))
