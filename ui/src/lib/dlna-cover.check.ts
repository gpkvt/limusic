import { generatedDlnaCover } from './dlna-cover.ts';
const first = generatedDlnaCover('server:a', 'Rock & <Roll>');
const svg = decodeURIComponent(first.split(',')[1]);
if (!svg.includes('Rock &amp; &lt;Roll&gt;') || svg.includes('<Roll>')) throw new Error('Unescaped playlist title');
if (first !== generatedDlnaCover('server:a', 'Rock & <Roll>')) throw new Error('Unstable generated art');
if (first === generatedDlnaCover('server:b', 'Rock & <Roll>')) throw new Error('Identical cover for distinct test IDs');
generatedDlnaCover('a', '\ud800');
console.log('ok');
