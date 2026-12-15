// Wide workstation display with a shallow curved fascia and a separate plinth.
cases.set('wide', {
    name: 'wide',
    label: 'Wide 16:9',
    height: 748,
    depth: 673,
    x: 52,
    y: 68,
    w: 896,
    h: 504,
    r: 10,
    bow: 13,
    bevel: 6,
    palette: ['fbf8f2 e9e6de d8d5ce', 'aca99f b6b2aa 9a978f 77746e', 'ffffff f0ede6 c9c5bf'],
    front: ({ rect, path, repeat, light, key, control }) =>
        path('M62 596H938Q952 596 952 613V722Q952 744 933 744H67Q48 744 48 722V613Q48 596 62 596Z', 'shell', '#928e87', 2) +
        path('M63 648L75 618H925L938 648Q500 673 63 648', 'wall') +
        path('M282 643Q282 691 353 691Q500 700 647 691Q718 691 718 643M355 692V744M645 692V744', null, '#9d9892', 1.6) +
        repeat(4, (i) => control(['previous','dimmer','brighter','next'][i],key(415 + 35 * i, 663, 22, 9, 4))) +
        light(564, 667) +
        control('power',key(591, 661, 39, 12, 6)) +
        path('M452 656l6-3v6zM496 656l-6-3v6zM610 650v6m-4-4a5 5 0 1 0 8 0', null, '#807c76', 1.5) +
        path(
            'M0 31Q0 12 21 11Q500 -9 979 11Q1000 12 1000 31L997 614Q997 633 978 634Q500 655 22 634Q3 633 3 614Z',
            'shell',
            '#a6a199',
            2
        ) +
        path('M3 41Q3 16 19 15Q500 -6 981 15Q998 16 997 41M8 616Q500 642 992 616', null, '#fffc', 3) +
        path(
            'M2 74Q2 64 12 64H44V581H14Q4 581 4 570M998 74Q998 64 988 64H956V581H987Q996 581 996 570',
            null,
            '#aaa69f',
            1.6
        ),
    gain:.6,
    ground:744,
    supports: [
        [[[0,613,744,14,452],[574,590,744,14,452],[598,684,744,12,450]]],
    ],
    solids: [
        [[[0,11,634,22,498],[126,11,634,22],[208,35,633,21],[370,81,600,22],[426,87,600,21],[654,87,600,21],[670,94,594,19,494]]],
    ],
    side: ({ rect, path, vents }) =>
        path('M95 34V612M156 45V611M0 64H94M0 582H94', null, '#706d69', 2) +
        rect(183, 151, 448, 370, 13, 'wall', '#74736d', 2) +
        vents(213, 170, 39, 326),
});
