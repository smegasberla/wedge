.equ a, b   # expect: E3003
.equ b, a   # expect: E3003
.text
.word a
