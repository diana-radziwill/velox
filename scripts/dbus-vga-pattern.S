/* Минимальный boot sector: три горизонтальные полосы RGB в VGA mode 13h.
 * Используется только изолированной тестовой ВМ, не требует ОС или дисков
 * пользователя. GNU as --32 и ld -m elf_i386 --oformat binary.
 */
.code16
.section .text
.global _start
_start:
    movw $0x0013, %ax
    int $0x10
    cli
    cld

    /* VGA DAC: palette index 1=red, 2=green, 3=blue, 6-bit channels. */
    movw $0x03c8, %dx
    movb $1, %al
    outb %al, %dx
    incw %dx
    movb $63, %al
    outb %al, %dx
    xorb %al, %al
    outb %al, %dx
    outb %al, %dx
    outb %al, %dx
    movb $63, %al
    outb %al, %dx
    xorb %al, %al
    outb %al, %dx
    outb %al, %dx
    outb %al, %dx
    movb $63, %al
    outb %al, %dx

    /* 320x200: 66 red rows, 68 green rows, 66 blue rows. */
    movw $0xa000, %ax
    movw %ax, %es
    xorw %di, %di
    movb $1, %al
    movw $21120, %cx
    rep stosb
    movb $2, %al
    movw $21760, %cx
    rep stosb
    movb $3, %al
    movw $21120, %cx
    rep stosb
1:  hlt
    jmp 1b

.org 510
.word 0xaa55
