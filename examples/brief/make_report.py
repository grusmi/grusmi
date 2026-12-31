import random
import sys
from pathlib import Path

LENGTH = 81_000
SEED = 7
DEFAULT_TARGET = Path(__file__).parent / "files" / "reports" / "minutes.txt"

DECISIONS = [
    "Se aprueba la decisión DEC-A17: comprar 4317 sacos de harina integral al molino de Quillay.",
    "Se aprueba la decisión DEC-B29: reducir a 862 las entregas mensuales de la ruta norte.",
    "Se aprueba la decisión DEC-C41: reservar 7054 litros de aceite para la campaña de invierno.",
    "Se aprueba la decisión DEC-D53: contratar 139 horas de mantenimiento para el horno dos.",
    "Se aprueba la decisión DEC-E68: devolver 2690 cajas defectuosas al proveedor de envases.",
    "Se aprueba la decisión DEC-F72: abrir 518 cupos de reparto para el depósito sur.",
]
SUBJECTS = [
    "El turno de la mañana",
    "El equipo de reparto",
    "La bodega central",
    "El área de calidad",
    "La cuadrilla de limpieza",
    "El turno de la noche",
    "La oficina de compras",
    "El taller",
]
VERBS = ["revisó", "ordenó", "registró", "midió", "comparó", "limpió", "contó", "describió"]
OBJECTS = [
    "las bandejas del horno uno",
    "los estantes del pasillo tres",
    "las planillas de temperatura",
    "los sacos abiertos de la semana",
    "las rutas habituales del centro",
    "los moldes de pan de molde",
    "las etiquetas de los envases",
    "los filtros de la campana",
]
ENDINGS = [
    "sin encontrar novedades.",
    "y todo quedó como estaba previsto.",
    "según la rutina de siempre.",
    "y dejó constancia en la bitácora.",
    "con el mismo resultado de la semana anterior.",
    "antes del cierre del día.",
    "y no hizo falta ningún cambio.",
    "tal como indica el procedimiento.",
]


def pick(source, options):
    return options[int(source.random() * len(options))]


def sentence(source):
    return " ".join(pick(source, options) for options in (SUBJECTS, VERBS, OBJECTS, ENDINGS))


def section(source, number):
    sentences = [sentence(source) for _ in range(5 + int(source.random() * 4))]
    return f"Sección {number}. " + " ".join(sentences)


def report():
    source = random.Random(SEED)
    sections = []
    while sum(map(len, sections)) < LENGTH:
        sections.append(section(source, len(sections) + 1))
    for index, decision in enumerate(DECISIONS):
        place = int(len(sections) * (0.03 + 0.19 * index))
        sections[place] += f" {decision}"
    return "\n\n".join(sections) + "\n"


def main():
    target = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_TARGET
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(report(), encoding="utf-8")


if __name__ == "__main__":
    main()
