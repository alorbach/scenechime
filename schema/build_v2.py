import json
from pathlib import Path

path = Path(__file__).with_name('project.schema.json')
schema = json.loads(path.read_text(encoding='utf-8'))
defs = schema['$defs']
string = {'type': ['string', 'null']}
number = {'type': ['number', 'null']}
u64 = {'oneOf': [{'$ref': '#/$defs/u64'}, {'type': 'null'}]}
boolean = {'type': ['boolean', 'null']}
strings = {'type': 'array', 'items': {'type': 'string'}}
def obj(properties, required=()):
    return {'type': 'object', 'additionalProperties': False, 'properties': properties, 'required': list(required)}
defs['voice_settings'] = obj({k: number for k in ('stability','similarity','style','speed')})
defs['cast_member'] = obj({**{k: string for k in ('provider','voice_id','name','model','look','size','reference_image')}, 'settings': {'oneOf': [{'$ref': '#/$defs/voice_settings'}, {'type':'null'}]}, 'tags': strings, 'child_voice': boolean, 'rules': strings, 'pronunciation': {'type':'object','additionalProperties':{'type':'string'}}})
defs['title_card'] = obj({'lines':strings,'start_ms':{'$ref':'#/$defs/u64'},'end_ms':{'$ref':'#/$defs/u64'}}, ('lines','start_ms','end_ms'))
defs['metadata'] = obj({**{k:string for k in ('title','series','title_song','cover','image_brief_markdown')},'number':{'type':['integer','null'],'minimum':0,'maximum':4294967295},'title_card':{'oneOf':[{'$ref':'#/$defs/title_card'},{'type':'null'}]},'unresolved_assets':{'type':'object','additionalProperties':{'type':'array','items':{'type':'string'}}}})
defs['loudness'] = obj({'lufs':{'type':'number'},'true_peak':{'type':'number'}},('lufs','true_peak'))
defs['ducking'] = obj({'depth_db':{'type':'number'},'hold_ms':{'$ref':'#/$defs/u64'}},('depth_db','hold_ms'))
defs['scene'] = obj({'id':{'type':'string'},'at':{'oneOf':[{'type':'string'},{'$ref':'#/$defs/anchor'}]},'image':string,'characters':strings,'prompt':string},('id','at'))
defs['exception'] = obj({'line_id':{'type':'string'},'reason':{'type':'string'},'approved_by':{'type':'string'},'code':string},('line_id','reason','approved_by'))
defs['cue']['properties'].update({**{k:string for k in ('line_id','scene','take','source','text_hash','purpose','bus','direction')},'gain_db':number,'fade_in_ms':u64,'fade_out_ms':u64,'loop':boolean,'duck':{'oneOf':[{'$ref':'#/$defs/ducking'},{'type':'null'}]}})
schema['properties'].update({'cast':{'type':'object','additionalProperties':{'$ref':'#/$defs/cast_member'}},'metadata':{'oneOf':[{'$ref':'#/$defs/metadata'},{'type':'null'}]},'loudness':{'oneOf':[{'$ref':'#/$defs/loudness'},{'type':'null'}]},'variants':strings,'render_profile':string,'scenes':{'type':'array','items':{'$ref':'#/$defs/scene'}},'exceptions':{'type':'array','items':{'$ref':'#/$defs/exception'}}})
path.write_text(json.dumps(schema, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')
