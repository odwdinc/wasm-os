#ifndef _MATH_H_
#define _MATH_H_

// Math constants
#define M_PI 3.14159265358979323846
#define M_PI_2 1.57079632679489661923

// Declare functions - compiler builtins will handle them
double sin(double x);
double cos(double x);
double tan(double x);
double atan2(double y, double x);
double atan(double x);
double sqrt(double x);
double fabs(double x);
double floor(double x);
double ceil(double x);
double pow(double x, double y);
double fmod(double x, double y);

// Integer versions
int abs(int x);
long labs(long x);

#endif