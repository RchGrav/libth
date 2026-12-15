cases.set('classic', {
    name: 'classic',
    label: 'Classic 4:3',
    height: 886,
    depth: 890,
    x: 80,
    y: 68,
    w: 840,
    h: 630,
    r: 36,
    bow: 19,
    bevel: 24,
    palette: ['e3dfce d5d1bf c4c0ae', '969280 999686 858170 615f57', 'fffbe8 d8d4c3 b8b4a4'],
    ground:885,
    base: ({ rect, path }) =>
        rect(160, 824, 680, 61, 13, 'wall') +
        rect(151, 835, 698, 42, 12, 'shell', '#635f53', 2) +
        rect(238, 756, 524, 79, 10, 'wall') +
        path('M239 816H761', null, '#47453e', 4),
    front: ({ rect, path, vents, light, key, control }) =>
        rect(1, 2, 998, 810, 27, 'wall', '#565347', 2) +
        rect(4, 3, 991, 801, 24, 'shell', '#fffcec', 3) +
        path('M7 735H993M36 736V802M965 736V802', null, '#827e70', 2) +
        path('M8 738H993', null, '#fff9e2', 2) +
        vents(69, 755, 24, 31, 9) +
        rect(612, 750, 225, 41, 7, 'rim') +
        rect(615, 752, 219, 36, 6, 'wall') +
        control('previous',key(633, 761, 34, 16)) +
        control('next',key(675, 761, 34, 16)) +
        control('dimmer',key(741, 761, 34, 16)) +
        control('brighter',key(783, 761, 34, 16)) +
        light(867, 770) +
        rect(891, 749, 47, 42, 6, 'lip') +
        control('power',key(896, 753, 37, 32)) +
        path('M914 760v8m-5-6a8 8 0 1 0 10 0', null, '#777366', 2),
    supports: [
        [[[0,835,885,12,348],[557,835,885,12,348],[574,838,885,12,345]]],
        [[[0,756,835,10,262],[420,756,835,10,262]]],
    ],
    solids: [
        [[[0,2,811,27],[165,2,811,27],[208,15,806,22],[350,60,752,24],[591,145,752,25],[868,145,752,25],[886,151,746,21,494]]],
    ],
    side: ({ rect, path, vents }) =>
        path('M70 27V784M182 38V783M198 39V783', null, '#4b493f', 4) +
        path('M77 27V784M187 38V783', null, '#fff5', 3) +
        vents(244, 132, 14, 100, 12) +
        vents(511, 201, 27, 109, 12) +
        vents(475, 635, 30, 67, 12) +
        rect(260, 320, 574, 264, 9, 'wall', '#0003', 3) +
        vents(288, 342, 43, 219, 12),
});
