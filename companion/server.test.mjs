import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtemp, writeFile, readFile, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

// A real local companion, isolated from the game and from external services.
test('staged link, browser origin, session and playback state', async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'musica-bridge-'));
  const server = fileURLToPath(new URL('./server.mjs', import.meta.url));
  const child = spawn(process.execPath, [server, dir], {stdio:['ignore','pipe','inherit']});
  try {
    const url = await new Promise((resolve, reject) => {
      let text = '';
      child.stdout.on('data', chunk => {
        text += chunk;
        const match = text.match(/http:\/\/(?:localhost|127\.0\.0\.1):[0-9]+\/[a-f0-9]+/);
        if (match) resolve(match[0]);
      });
      child.on('error', reject);
      child.on('exit', () => reject(Error('Companion exited')));
    });
    const origin = new URL(url).origin;
    const post = (route, body, requestOrigin=origin) => fetch(url+'/'+route, {method:'POST',headers:{Origin:requestOrigin,'Content-Type':'application/json'},body:JSON.stringify(body)});
    assert.equal((await fetch(url)).status, 200);
    assert.equal(await (await fetch(url+'/request')).json(), null);
    assert.equal((await post('stage',{url:'https://music.youtube.com/watch?v=abcdefghijk&list=PL'})).status,200);
    assert.equal(await readFile(path.join(dir,'youtube-paste.txt'),'utf8'),'https://www.youtube.com/watch?v=abcdefghijk\n');
    for (const invalid of ['https://youtube.com.evil/watch?v=abcdefghijk','https://youtube.com/playlist?list=PL','https://youtube.com@evil/watch?v=abcdefghijk','https://youtu.be/abc']) {
      assert.equal((await post('stage',{url:invalid})).status,400);
    }
    assert.equal((await post('stage',{url:'https://youtu.be/abcdefghijk'},'https://example.com')).status,403);
    await writeFile(path.join(dir,'youtube-request.txt'),'1\t123-1\tabcdefghijk\n');
    assert.deepEqual(await (await fetch(url+'/request')).json(),{key:'123-1',video:'abcdefghijk'});
    const state={key:'123-1',position:1234,duration:4567,state:'playing',title:'Fixture',lrc:'[00:01.00]First'};
    assert.equal((await post('state',{...state,key:'old'})).status,409);
    assert.equal((await post('state',{...state,position:-5})).status,400);
    assert.equal((await post('state',state)).status,200);
    assert.match(await readFile(path.join(dir,'youtube-state.txt'),'utf8'),/^1\t123-1\t\d+\t1234\t4567\tplaying\tFixture\n\[00:01.00\]First$/);
    await writeFile(path.join(dir,'youtube-request.txt'),'1\tstop\t-\n');
    assert.equal(await (await fetch(url+'/request')).json(),null);
    assert.equal((await post('state',state)).status,409);
  } finally {
    const exited = new Promise(resolve => child.once('exit',resolve));
    if (child.exitCode === null) { child.kill(); await exited; }
    await rm(dir,{recursive:true,force:true});
  }
});
