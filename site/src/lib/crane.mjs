export const UPRIGHT = [640, 330, 712, 175, 652, 125, -4];
export const STRIKE = [655, 205, 585, 255, 600, 434, -86];
export const ASLEEP = [632, 325, 640, 150, 622, 236, -52];

export const SHAPES = {
  raised: 'M785 395L742 474L796 505',
  standing: 'M822 395L826 492L820 592',
  stone: 'M779 520Q783 501 802 503Q823 506 821 523Q818 541 799 540Q780 539 779 520Z',
  tail: 'M850 270C935 280 990 350 994 462C968 424 948 412 926 408C932 432 930 446 924 462C900 418 868 398 838 392Z',
  body: 'M711 306C716 246 800 232 862 264C914 292 936 336 950 388C910 374 884 410 822 408C752 406 706 366 711 306Z',
  wing: 'M768 300C822 288 880 308 924 372C880 362 850 384 812 372C780 362 764 334 768 300Z',
  feather: 'M800 330C836 328 864 340 884 356',
  beak: 'M-15 -9L-104 4L-15 10Z',
  crown: 'M-21 -11C-12 -27 13 -27 20 -12C6 -15 -8 -14 -21 -11Z',
};

export const mix = (from, to, amount) => from + (to - from) * amount;
export const blend = (from, to, amount) => from.map((value, index) => mix(value, to[index], amount));
export const neckOf = ([a, b, c, d, x, y]) => `M738 318C${a} ${b} ${c} ${d} ${x} ${y}`;
export const headOf = ([, , , , x, y, angle]) => `translate(${x} ${y}) rotate(${angle})`;

export const DROP = 78;
export const legOf = (reach) => `M785 395L${mix(742, 762, reach)} ${mix(474, 490, reach)}L${mix(796, 798, reach)} ${505 + DROP * reach}`;
