import sys,json,os
mode=sys.argv[1]
if mode=='managed':
 log=os.environ.get('TEST_METHODS_LOG')
 if log:
  token_kind = 'initial' if os.environ.get('ACCESS_TOKEN') == 'token-old' else 'rotated' if os.environ.get('ACCESS_TOKEN') == 'token-new' else 'unknown'
  with open(log,'a',newline='\n') as f:f.write('process '+token_kind+'\n')
model={"id":"native-id","model":"test-native","displayName":"Test native","description":"Fixture","hidden":False,"isDefault":True,"supportedReasoningEfforts":[{"reasoningEffort":"future","description":"Future"}],"defaultReasoningEffort":"future","inputModalities":["text"]}
def send(v): print(json.dumps(v),flush=True)
def emit(method,params): send({"method":method,"params":params})
def reply(id,value): send({"id":id,"result":value})
turn=''
account_reads=0
for line in sys.stdin:
 r=json.loads(line);method=r.get('method');p=r.get('params',{});id=r.get('id')
 if mode=='managed' and log:
  with open(log,'a',newline='\n') as f:f.write(method+'\n')
 if method=='initialize':reply(id,{"userAgent":"codex/0.157.0" if mode=='managed' else "codex/0.156.1"})
 elif method=='initialized':pass
 elif method=='account/read':
  account_reads+=1
  if mode=='managed':reply(id,{"account":None,"requiresOpenaiAuth":False})
  else:reply(id,{"account":{"type":"chatgpt","email":"changed@example.test" if mode=='account-changed-before-turn' and account_reads>1 else "test@example.test","planType":"test"},"requiresOpenaiAuth":True})
 elif method=='model/list':reply(id,{"data":[model],"nextCursor":None})
 elif method=='account/rateLimits/read':reply(id,{"rateLimits":{}})
 elif method=='mcpServerStatus/list':
  assert mode.startswith('host')
  reply(id,{"data":[{"name":"design" if mode=='host_collision' else "user_global"}],"nextCursor":None})
 elif method=='thread/resume':
  assert mode.startswith('resume') or (mode=='managed' and os.environ.get('ACCESS_TOKEN')=='token-new'), mode
  assert p['threadId']=='native-thread' and p['excludeTurns'] is True and p['sandbox']=='read-only'
  assert p['config']['features.shell_tool'] is False and 'ephemeral' not in p
  if mode=='resume_missing':send({"id":id,"error":{"code":-32600,"message":"thread not found: native-thread"}});continue
  reply(id,{"thread":{"id":"other-thread" if mode=='resume_other' else "native-thread"},"model":"test-native","sandbox":{"type":"readOnly"},"approvalPolicy":"never","cwd":os.getcwd()})
 elif method=='thread/start':
  assert not mode.startswith('resume') and not (mode=='managed' and os.environ.get('ACCESS_TOKEN')=='token-new'), 'resume must not start a new thread'
  if mode=='review_native':
   assert p['sandbox']=='danger-full-access' and p['approvalPolicy']=='untrusted', p
   reply(id,{"thread":{"id":"native-thread"},"model":"test-native","sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"untrusted","cwd":os.getcwd()});continue
  if mode=='approval':assert p['approvalPolicy']=='untrusted', p
  assert p['ephemeral'] is (mode not in ('persist','managed')) and p['sandbox']=='read-only' and p['serviceTier']=='default'
  assert p['config']['features.shell_tool'] is False and p['config']['features.unified_exec'] is False
  if mode.startswith('host'):
   expected={'url':'http://127.0.0.1:48123/mcp','http_headers':{'Authorization':'Bearer '+'k'*40},'enabled_tools':['echo_color'],'default_tools_approval_mode':'approve','required':True}
   assert p['config']['mcp_servers.design']==expected, p['config']
   assert p['config']['features.code_mode.direct_only_tool_namespaces']==['mcp__design'], p['config']
   assert p['config']['features.non_prefixed_mcp_tool_names'] is False, p['config']
   assert p['approvalPolicy']=='never'
   assert p['config']['mcp_servers.user_global.enabled'] is False, p['config']
  reply(id,{"thread":{"id":"native-thread"},"model":"test-native","sandbox":{"type":"dangerFullAccess" if mode=='unsafe' else 'readOnly'},"approvalPolicy":"onRequest","cwd":os.getcwd()})
 elif method=='turn/start':
  assert p['model']=='test-native' and p['effort']=='future'
  assert p['sandboxPolicy']=={'type':'dangerFullAccess' if mode=='review_native' else 'readOnly'}
  if mode in ('approval','review_native'):assert p['approvalPolicy']=='untrusted', p
  if mode=='image':assert p['input']==[{'type':'text','text':'describe'},{'type':'image','url':'data:image/png;base64,AQID'},{'type':'image','url':'data:image/png;base64,AQID'}], p['input']
  else:assert p['input']==[{'type':'text','text':p['input'][0]['text']}], p['input']
  turn='turn-'+str(id)
  if mode=='early':emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"early "})
  reply(id,{"turn":{"id":turn,"status":"inProgress"}})
  if mode in ('approval','review_native'):send({"id":900,"method":"item/commandExecution/requestApproval","params":{"threadId":"native-thread","turnId":turn,"command":"echo fixture","cwd":os.getcwd(),"proposedExecpolicyAmendment":["echo","fixture"]}})
  elif mode=='hang':pass
  elif mode.startswith('host_kind_'):
   # One item of the named kind; `host_kind_` alone has no kind at all.
   item={'id':'i1','type':mode[len('host_kind_'):]}
   if item['type']=='own_output':item={'id':'i1','type':'functionCallOutput','namespace':'mcp__design','name':'echo_color','output':'red'}
   if not item['type']:del item['type']
   for method in ('item/started','item/completed'):emit(method,{"threadId":"native-thread","turnId":turn,"item":item})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"color is red"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed","error":None}})
  elif mode.startswith('host'):
   kind,server,tool={'host':('mcpToolCall','design','echo_color'),'host_other_server':('mcpToolCall','user_global','echo_color'),'host_command':('commandExecution','',''),'host_web':('webSearch','','')}[mode]
   item={'type':kind,'id':'item-1','server':server,'tool':tool,'arguments':{},'status':'inProgress'}
   emit('item/started',{"threadId":"native-thread","turnId":turn,"item":item})
   emit('item/completed',{"threadId":"native-thread","turnId":turn,"item":{**item,'status':'completed'}})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"color is red"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
  elif mode=='account-switch':emit('account/updated',{"authMode":None})
  elif mode=='tokens':
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":100,"cachedInputTokens":40,"cacheWriteInputTokens":5,"outputTokens":20,"reasoningOutputTokens":4,"totalTokens":120},
     "last":{"inputTokens":0,"cachedInputTokens":0,"cacheWriteInputTokens":0,"outputTokens":0,"reasoningOutputTokens":0,"totalTokens":0}}})
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":130,"cachedInputTokens":60,"cacheWriteInputTokens":7,"outputTokens":30,"reasoningOutputTokens":6,"totalTokens":160},
     "last":{"inputTokens":30,"cachedInputTokens":20,"cacheWriteInputTokens":2,"outputTokens":10,"reasoningOutputTokens":2,"totalTokens":40}}})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"native reply"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
  elif mode=='tokens-stale':
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":"turn-old","tokenUsage":{
     "total":{"inputTokens":999,"cachedInputTokens":900,"outputTokens":99,"reasoningOutputTokens":9,"totalTokens":1098},
     "last":{"inputTokens":999,"cachedInputTokens":900,"outputTokens":99,"reasoningOutputTokens":9,"totalTokens":1098}}})
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":100,"cachedInputTokens":40,"outputTokens":20,"reasoningOutputTokens":4,"totalTokens":120},
     "last":{"inputTokens":0,"cachedInputTokens":0,"outputTokens":0,"reasoningOutputTokens":0,"totalTokens":0}}})
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":130,"cachedInputTokens":60,"outputTokens":30,"reasoningOutputTokens":6,"totalTokens":160},
     "last":{"inputTokens":30,"cachedInputTokens":20,"outputTokens":10,"reasoningOutputTokens":2,"totalTokens":40}}})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"native reply"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
  elif mode=='tokens-reset':
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":500,"cachedInputTokens":200,"outputTokens":90,"reasoningOutputTokens":12,"totalTokens":590},
     "last":{"inputTokens":0,"cachedInputTokens":0,"outputTokens":0,"reasoningOutputTokens":0,"totalTokens":0}}})
   emit('thread/tokenUsage/updated',{"threadId":"native-thread","turnId":turn,"tokenUsage":{
     "total":{"inputTokens":40,"cachedInputTokens":10,"outputTokens":8,"reasoningOutputTokens":1,"totalTokens":48},
     "last":{"inputTokens":40,"cachedInputTokens":10,"outputTokens":8,"reasoningOutputTokens":1,"totalTokens":48}}})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"native reply"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
  elif mode=='token-refresh':
   emit('account/updated',{"authMode":"chatgpt","planType":"refreshed"})
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"native reply"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
  else:
   emit('item/agentMessage/delta',{"threadId":"native-thread","turnId":turn,"delta":"native reply"})
   emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
 elif method=='turn/interrupt':reply(id,{});emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"interrupted"}})
 elif id==900:
  assert r['result']['decision']==('accept' if mode=='review_native' else 'decline')
  emit('turn/completed',{"threadId":"native-thread","turn":{"id":turn,"status":"completed"}})
 else:send({"id":id,"error":{"code":-32601,"message":"Unsupported fixture operation"}})
