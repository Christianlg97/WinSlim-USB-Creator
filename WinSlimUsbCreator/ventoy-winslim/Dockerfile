# Entorno de compilacion del GRUB de Ventoy: el mismo CentOS 7 (gcc 4.8.5,
# binutils 2.27) que usa el CI oficial de Ventoy, para que GRUB 2.04 compile
# sin las incompatibilidades de los compiladores modernos.
FROM centos:7

RUN sed -i \
    -e 's/^mirrorlist/#mirrorlist/' \
    -e 's/^#baseurl/baseurl/' \
    -e 's/mirror\.centos\.org/vault.centos.org/' \
    /etc/yum.repos.d/*.repo && \
    yum -y -q install \
        gcc make autoconf automake libtool gettext gettext-devel bison flex \
        glibc-devel glibc.i686 glibc-devel.i686 libgcc.i686 \
        python patch xz which file && \
    yum clean all
