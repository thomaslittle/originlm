"""A small copy of `opencode serve` (OpenCode 2), as far as tool servers go.

The test starts Python in a folder where this file is called `serve`, so the
command line is the real one. As in the real program every session in one
process is offered every tool server of that process, a session's rules decide
with the last one that matches, and `--stdio` ends the process when its input
closes. The model and the tools are the test's own HTTP servers.
"""
import base64,fnmatch,json,os,queue,socketserver,sys,threading,time,urllib.request
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from pathlib import Path
port=next(int(a.split('=')[1]) for a in sys.argv if a.startswith('--port='))
state=Path(os.environ['XDG_STATE_HOME'])
# As with the real one, a server that gets no port ends with an error.
if '--stdio' in sys.argv and (state/'no-port').exists():sys.exit(1)
login='Basic '+base64.b64encode(('opencode:'+os.environ['OPENCODE_SERVER_PASSWORD']).encode()).decode()
config=json.loads((Path(os.environ['OPENCODE_CONFIG_DIR'])/'opencode.json').read_text())
model_url=config['providers']['fixture']['settings']['baseURL']+'/chat/completions'
policies=json.loads(os.environ.get('OPENCODE_CONFIG_CONTENT','{}')).get('policies',[])
web=urllib.request.build_opener(urllib.request.ProxyHandler({}))
servers,sessions,listeners={},{},[]
def post(url,body,headers={}):
 return web.open(urllib.request.Request(url,json.dumps(body).encode(),{'content-type':'application/json',**headers}),timeout=10).read().decode()
def rpc(server,method,params={}):
 return json.loads(post(server['url'],{'jsonrpc':'2.0','id':1,'method':method,'params':params},server['headers']))['result']
def status(server):
 try:rpc(server,'tools/list');return 'connected'
 except OSError:return 'failed'
def meet(server):
 try:rpc(server,'initialize',{'protocolVersion':'2025-06-18'})
 except OSError:pass
def offered(session):
 names={f'{alias}_{tool["name"]}':(server,tool['name']) for alias,server in servers.items() for tool in rpc(server,'tools/list')['tools']}
 names['shell']=names['opencode_session_prompt']=None
 def allowed(name):
  rules=[r for r in session['permissions'] if fnmatch.fnmatchcase(name,r['action'])]
  return bool(rules) and rules[-1]['effect']=='allow'
 return {name:tool for name,tool in names.items() if allowed(name)}
def ask(session,messages,tools):
 text=post(model_url,{'messages':messages,'tools':[{'type':'function','function':{'name':n}} for n in tools]})
 return json.loads(text.split('data: ')[1])['choices'][0]['delta']
# Like the real one: conversations are in the person's folder, for every server.
def kept(name):return state/f'chat-{name}'
def keep(session):kept(session['id']).write_text(json.dumps(session))
def turn(session,text,mid):
 def send(kind,durable=True,last=False,**data):
  event={'type':kind,'data':{'sessionID':session['id'],**data}}
  if durable:
   session['seq']+=1;event['durable']={'aggregateID':session['id'],'seq':session['seq'],'version':1}
  if last:keep(session)
  for q in listeners:q.put(event)
 session['turns']+=1;message=f'msg_{session["turns"]}'
 send('session.execution.started')
 if 'silence' in text:return
 if 'crash' in text:time.sleep(.3);os._exit(1)
 tools=offered(session);messages=session['messages'];messages.append({'role':'user','content':text,'id':mid});answer=ask(session,messages,tools)
 for call in answer.get('tool_calls',[]):
  name=call['function']['name'];ids={'assistantMessageID':message,'id':call['id']}
  send('session.tool.input.started',name=name,**ids);send('session.tool.called',input={},executed=False,**ids)
  if tools.get(name):
   result=rpc(tools[name][0],'tools/call',{'name':tools[name][1],'arguments':{}})['content'][0]['text'];send('session.tool.success',content=[],executed=False,**ids)
  else:
   result=f'No tool named "{name}" is currently available.';send('session.tool.failed',error={'type':'tool.execution','message':result},executed=False,**ids)
  messages.append({'role':'tool','content':result});message+='b';answer=ask(session,messages,tools)
 send('session.text.started',assistantMessageID=message,ordinal=0)
 send('session.text.ended',assistantMessageID=message,ordinal=0,text=answer['content'])
 messages.append({'role':'assistant','content':answer['content']});send('session.execution.succeeded',last=True)
class Handler(BaseHTTPRequestHandler):
 protocol_version='HTTP/1.1'
 def log_message(self,*_):pass
 def reply(self,data=None,code=200,raw=None):
  body=json.dumps(raw).encode() if raw else b'' if data is None else json.dumps({'data':data}).encode()
  self.send_response(204 if data is None and code==200 else code);self.send_header('content-type','application/json');self.send_header('content-length',str(len(body)));self.end_headers();self.wfile.write(body)
 def handle_any(self):
  raw=self.rfile.read(int(self.headers.get('content-length') or 0));body=json.loads(raw) if raw else {}
  path=self.path.split('?')[0];step=path.split('/')
  if self.headers.get('authorization')!=login:return self.reply({},401)
  route=(self.command,path)
  if route==('GET','/api/provider'):return self.reply([])
  if route==('GET','/api/model'):return self.reply([{'id':'m','providerID':'fixture'}])
  if route==('GET','/api/mcp'):return self.reply([{'name':n,'status':{'status':status(s)}} for n,s in servers.items()])
  if self.command=='PUT' and path.startswith('/api/experimental/mcp/'):servers[step[-1]]=body['config'];meet(body['config']);return self.reply()
  if route==('POST','/api/session'):
   session={'id':f'ses_{port}_{len(sessions)}','seq':0,'turns':0,'messages':[],**body};sessions[session['id']]=session
   keep(session);return self.reply(session)
  if route==('GET','/api/event'):
   mine=queue.Queue();listeners.append(mine);self.send_response(200);self.send_header('content-type','text/event-stream');self.send_header('connection','close');self.end_headers();self.wfile.flush()
   while True:self.wfile.write(f'data: {json.dumps(mine.get())}\n\n'.encode());self.wfile.flush()
  if not kept(step[3]).exists():return self.reply(raw={'_tag':'SessionNotFoundError','sessionID':step[3]},code=404)
  if step[3] not in sessions:sessions[step[3]]=json.loads(kept(step[3]).read_text())
  session=sessions[step[3]]
  if self.command=='DELETE':
   kept(session['id']).unlink()
   if (state/'end-at-delete').exists():(state/'end-at-delete').unlink();os._exit(1)
   return self.reply()
  if step[-1]=='message':
   assert self.path.endswith('?limit=200');return self.reply([{'id':m.get('id','msg_x'),'type':m['role'],'text':m['content']} for m in session['messages'] if m['role']!='tool'][::-1])
  if step[-1]=='shell':session['messages'].append({'role':'shell','content':body['command']});keep(session);return self.reply()
  if step[-1]=='prompt':threading.Thread(target=turn,args=(session,body['text'],body.get('id') or f'msg_{time.time_ns()}'),daemon=True).start();return self.reply({'sessionID':session['id']})
  self.reply({})
 do_GET=do_POST=do_PUT=do_DELETE=handle_any
def watch():
 while sys.stdin.buffer.read(1):pass
 os._exit(0)
if '--stdio' in sys.argv:threading.Thread(target=watch,daemon=True).start()
class Server(ThreadingHTTPServer):
 daemon_threads=True
 # Python's own asks the network for this computer's full name first, which
 # can take longer than a test on macOS.
 def server_bind(self):socketserver.TCPServer.server_bind(self);self.server_name,self.server_port='127.0.0.1',self.server_address[1]
 def handle_error(self,*_):pass
# A forgotten copy ends by itself.
threading.Timer(60,lambda:os._exit(3)).start()
server=Server(('127.0.0.1',port),Handler);port=server.server_port
for name in config.get('mcp',{}).get('servers',{}):
 rules=[r for r in policies if r['action']=='mcp.use' and fnmatch.fnmatchcase(name,r['resource'])]
 if not rules or rules[-1]['effect']=='allow':(state/f'started-{port}-{name}').write_text('')
(state/f'argv-{port}').write_text(json.dumps(sys.argv))
if '--stdio' in sys.argv:print('a plugin says hello');print(json.dumps({'url':f'http://127.0.0.1:{port}'}),flush=True)
server.serve_forever()
