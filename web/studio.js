cases.set('studio', {
    name: 'studio',
    label: 'Studio 4:3',
    height: 875,
    depth: 915,
    x: 68,
    y: 52,
    w: 864,
    h: 648,
    r: 27,
    bow: 12,
    bevel: 22,
    rim: '101114 17191c 2c3035 62666c',
    ground:874,
    supports: [
        ...[-370,370].flatMap(x=>[0,734].map(z=>[[[z,834,874,5,76],[z+120,834,874,5,76]],x])),
    ],
    solids: [
        [[[0,1,849,10],[908,1,849,10],[914,5,845,9,495]]],
    ],
    palette: ['51545a 383c42 26282e', '1d2024 33353a 25272c 131418', '999da1 575b60 292b2e'],
    front: ({ rect, path, repeat, light, key, vents, control }) =>
        rect(53, 830, 153, 44, 7, 'lip') +
        rect(794, 830, 153, 44, 7, 'lip') +
        rect(1, 1, 998, 849, 10, 'shell', '#74767a', 2) +
        rect(21, 16, 958, 719, 9, 'lip', '#121318', 2) +
        rect(14, 751, 972, 83, 4, 'wall', '#131519', 3) +
        vents(42, 767, 20, 48, 8) +
        repeat(5, (i) => control(['previous','play','next','fit','reset'][i],key(239 + i * 43, 784, 32, 22, 2))) +
        rect(245, 771, 17, 5, 1, '#ffc266') +
        repeat(4, (i) => {
            const x = 550 + 80 * i;
            return control(['brightness','contrast','saturation','vsyncDrift'][i],
                rect(x - 28, 764, 56, 56, 28, '#101116', '#68696b', 2) +
                rect(x - 21, 770, 42, 42, 21, 'dial') +
                rect(x - 18, 773, 36, 36, 18, 'shell') +
                path(`M${x} 773v12`, null, '#e4e2d7', 3),true
            );
        }) +
        light(866, 793) +
        control('power',key(900, 772, 42, 38, 3)) +
        rect(907, 780, 28, 4, 1, '#db6738'),
    side: ({ path, rect, vents, repeat }) =>
        path('M95 12V838M865 12V838', null, '#090b0e', 6) +
        repeat(3, (i) => vents(174, 88 + i * 88, 48, 62, 13)) +
        vents(174, 687, 48, 64, 13) +
        repeat(4, (i) => rect(i < 2 ? 121 : 828, i % 2 ? 786 : 40, 17, 17, 9, '#101116', '#64676a', 2)),
});
