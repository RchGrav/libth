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
    front: ({ rect, path, vents, light, key, control }) =>
        rect(160, 824, 680, 61, 13, 'wall') +
        rect(151, 835, 698, 42, 12, 'shell', '#635f53', 2) +
        path('M237 835L276 778H724L763 835Z', 'wall') +
        rect(199, 807, 602, 15, 6, '#454337') +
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
    inset: 15.2,
    foot: ({ path }) =>
        path('M-5 838H561Q575 838 575 850V882H-5Z', 'wall') + path('M57 841V794H446L506 841Z', '#5d5b52'),
    side: ({ rect, path, vents }) =>
        path(
            'M-10 20Q-10 3 20 3H163L174 12H222L569 136Q590 145 629 145H859Q886 145 886 170V725Q886 752 860 752H350L208 806H-8Z',
            'wall',
            '#514f48',
            3
        ) +
        path('M70 5V803M182 14V810M198 14V808', null, '#4b493f', 4) +
        path('M77 5V800M187 16V800', null, '#fff5', 3) +
        vents(244, 132, 14, 100, 12) +
        vents(511, 201, 27, 109, 12) +
        vents(475, 635, 30, 67, 12) +
        rect(260, 320, 574, 264, 9, 'wall', '#0003', 3) +
        vents(288, 342, 43, 219, 12),
});
