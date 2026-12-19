// Run the same worker and decoders as the exported recording.
'use strict';
const fs = require('node:fs'), assert = require('node:assert/strict');
const path = require('node:path'), vm = require('node:vm');
const bytes = fs.readFileSync(process.argv[2]).toString('base64');
const terminal = process.argv[3] === 'terminal';
const modules = ['mouse','chunk','reader','history','search_worker'];
const js = modules.map(name=>fs.readFileSync(path.join(__dirname,name+'.js'),'utf8')).join('\n');
const self = {};
let result, channel;
class WorkerChannel extends MessageChannel {
    constructor() { super(); channel=this; }
}
vm.runInNewContext(js+'\nthSearchWorker()', {self, TextDecoder, atob, MessageChannel:WorkerChannel,
    fzstd:require('./fzstd.js'), postMessage:value=>{result=value;}});
function find(query,region,place) {
    const scope={start:0,end:124999999,center:Math.round(place*1e9),region,place,smooth:false};
    self.onmessage({data:{generation:1,height:10,query,scope,source:{chunks:[[0,bytes]]}}});
    assert(result.done);
    return Array.from(result.rows,r=>r.text);
}
assert.deepEqual(find('hide',null,0),[]);
assert.deepEqual(find('def',null,0),terminal ? ['abcdefgh'] : []);
for (const at of [0, 1/16]) {
    assert.deepEqual(find('def',{x:0,y:0},at),terminal ? ['abcdefgh'] : []);
    assert.deepEqual(find('efgh',{x:0,y:0},at),terminal ? ['abcdefgh'] : ['efgh']);
}
channel.port1.close();
channel.port2.close();
